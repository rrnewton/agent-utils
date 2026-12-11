//! Gateway doorbell tests against a scripted local WebSocket server (plain `ws://` on loopback).
//! No Discord, no network beyond 127.0.0.1.

use std::collections::HashSet;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chat_subscription::{
    BackendConfiguration, ChannelId, ChatSubscription, CommittableEvent, SenderId,
    SubscribeRequest, SubscriptionItem,
};
use chat_subscription_discord::gateway::{self, FatalKind, GatewaySettings, INTENTS};
use chat_subscription_discord::ids::Snowflake;
use chat_subscription_discord::plugin::{DiscordBackend, CONFIG_SCHEMA};
use chat_subscription_discord::transport::{
    DiscordChannel, DiscordMessage, DiscordRest, FakeRest, RestError, Token,
};
use serde_json::{json, Value};
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::CloseFrame;
use tungstenite::{Message, WebSocket};

const BOT: u64 = 1_545_796_614_826_889_226;
const CHANNEL: u64 = 1_545_796_158_423_826_452;
const OTHER_CHANNEL: u64 = 1_111_111_111_111_111_111;
const OWNER: u64 = 1_388_240_568_840_360_148;

/// A unique, empty state directory, removed on drop.
struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "discord-gateway-test-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        Self(path)
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

type Socket = WebSocket<TcpStream>;

/// The next text frame as JSON, or `{"closed": true}` once the client closes or drops the
/// connection (the client drops it without a closing handshake when it reconnects).
fn read_json(socket: &mut Socket) -> Value {
    loop {
        match socket.read() {
            Ok(Message::Text(text)) => return serde_json::from_str(text.as_str()).expect("json"),
            Ok(Message::Close(_)) | Err(_) => return json!({"closed": true}),
            Ok(_) => {}
        }
    }
}

/// Read until a non-heartbeat frame arrives, answering heartbeats with ACKs.
fn read_skipping_heartbeats(socket: &mut Socket) -> Value {
    loop {
        let frame = read_json(socket);
        if frame["op"] == json!(1) {
            send(socket, &json!({"op": 11}));
            continue;
        }
        return frame;
    }
}

fn send(socket: &mut Socket, value: &Value) {
    socket
        .send(Message::text(value.to_string()))
        .expect("server send");
}

fn hello(socket: &mut Socket, interval_ms: u64) {
    send(
        socket,
        &json!({"op": 10, "d": {"heartbeat_interval": interval_ms}}),
    );
}

fn dispatch(socket: &mut Socket, seq: u64, kind: &str, data: &Value) {
    send(socket, &json!({"op": 0, "s": seq, "t": kind, "d": data}));
}

/// Prove the client has processed every frame through sequence `seq`, by
/// requesting a heartbeat (op 1) after them. Frames are handled in order and
/// a heartbeat is only ever sent between frames, so one carrying `seq` can
/// only go out once the handler for `seq` itself has run, ring included. A
/// heartbeat carrying an older sequence is skipped, with its ACK sent so it
/// cannot look unanswered.
fn processed_through(socket: &mut Socket, seq: u64) {
    send(socket, &json!({"op": 1, "d": null}));
    loop {
        let frame = read_json(socket);
        assert!(
            frame.get("closed").is_none(),
            "connection closed before sequence {seq} was processed"
        );
        if frame["op"] == json!(1) {
            if frame["d"] == json!(seq) {
                return;
            }
            send(socket, &json!({"op": 11}));
        }
    }
}

/// A server that runs `script` once per accepted connection, in order.
fn server(
    scripts: Vec<Box<dyn FnOnce(Socket, String) + Send>>,
) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!(
        "ws://{}/?v=10&encoding=json",
        listener.local_addr().expect("addr")
    );
    let base = format!("ws://{}", listener.local_addr().expect("addr"));
    listener.set_nonblocking(true).expect("nonblocking");
    let handle = std::thread::spawn(move || {
        for script in scripts {
            // Bounded: a client that never connects fails the test instead of hanging it.
            let until = Instant::now() + Duration::from_secs(15);
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < until, "no client connection within 15 s");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("accept: {error}"),
                }
            };
            stream.set_nonblocking(false).expect("blocking");
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .expect("timeout");
            let socket = tungstenite::accept(stream).expect("handshake");
            script(socket, base.clone());
        }
    });
    (url, handle)
}

fn settings(url: &str, dir: &Dir, budget: u32) -> GatewaySettings {
    GatewaySettings {
        url: url.to_owned(),
        token: Token::new("test-token".to_owned()).expect("token"),
        bot: Snowflake::from_u64(BOT),
        channels: HashSet::from([Snowflake::from_u64(CHANNEL)]),
        threads: gateway::known_threads(),
        state_dir: dir.0.clone(),
        identify_budget: budget,
    }
}

fn counter() -> (Arc<AtomicUsize>, gateway::Ring) {
    let count = Arc::new(AtomicUsize::new(0));
    let ring = {
        let count = Arc::clone(&count);
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }) as gateway::Ring
    };
    (count, ring)
}

fn wait_for(what: &str, condition: impl Fn() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < until, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn identify_ring_on_subscribed_posts_reconnect_resumes_with_the_session() {
    let dir = Dir::new("resume");
    let (seen_tx, seen_rx) = mpsc::channel::<Value>();
    let first = {
        let seen_tx = seen_tx.clone();
        Box::new(move |mut socket: Socket, base: String| {
            hello(&mut socket, 300);
            let identify = read_skipping_heartbeats(&mut socket);
            seen_tx.send(identify).expect("seen");
            dispatch(
                &mut socket,
                1,
                "READY",
                &json!({"session_id": "s-1", "resume_gateway_url": base}),
            );
            dispatch(
                &mut socket,
                2,
                "MESSAGE_CREATE",
                &json!({"channel_id": CHANNEL.to_string(), "id": "9"}),
            );
            dispatch(
                &mut socket,
                3,
                "MESSAGE_CREATE",
                &json!({"channel_id": OTHER_CHANNEL.to_string(), "id": "10"}),
            );
            // A heartbeat carries the last sequence number.
            let heartbeat = read_json(&mut socket);
            seen_tx.send(heartbeat).expect("seen");
            send(&mut socket, &json!({"op": 11}));
            // Ask the client to reconnect.
            send(&mut socket, &json!({"op": 7, "d": null}));
            let _ = read_json(&mut socket);
        }) as Box<dyn FnOnce(Socket, String) + Send>
    };
    let second = Box::new(move |mut socket: Socket, _base: String| {
        hello(&mut socket, 300);
        let resume = read_skipping_heartbeats(&mut socket);
        seen_tx.send(resume).expect("seen");
        dispatch(&mut socket, 4, "RESUMED", &json!({}));
        dispatch(
            &mut socket,
            5,
            "MESSAGE_UPDATE",
            &json!({"channel_id": CHANNEL.to_string(), "id": "9"}),
        );
        std::thread::sleep(Duration::from_millis(600));
        let _ = socket.close(None);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![first, second]);
    let (rings, ring) = counter();
    let handle = gateway::start(settings(&url, &dir, 5), ring).expect("start");

    let identify = seen_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("identify");
    assert_eq!(identify["op"], json!(2));
    assert_eq!(identify["d"]["token"], json!("test-token"));
    assert_eq!(identify["d"]["intents"], json!(INTENTS));
    // GUILDS | GUILD_MESSAGES | MESSAGE_CONTENT. No reaction or DM intent:
    // the bridge contract has no inbound reaction event to deliver.
    assert_eq!(INTENTS, 1 | (1 << 9) | (1 << 15));
    assert_eq!(INTENTS & (1 << 10), 0);
    let heartbeat = seen_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("heartbeat");
    assert_eq!(heartbeat, json!({"op": 1, "d": 3}));
    let resume = seen_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("resume");
    assert_eq!(resume["op"], json!(6));
    assert_eq!(resume["d"]["session_id"], json!("s-1"));
    assert_eq!(resume["d"]["seq"], json!(3));
    // READY, the subscribed post, RESUMED and the subscribed edit ring; the other channel does not.
    wait_for("four rings", || rings.load(Ordering::SeqCst) == 4);
    assert_eq!(handle.status().identifies(), 1);
    assert_eq!(handle.status().resumes(), 1);
    drop(handle);
    server.join().expect("server");
    assert_eq!(
        rings.load(Ordering::SeqCst),
        4,
        "the other channel never rang"
    );
}

#[test]
fn a_restart_resumes_the_saved_session_instead_of_identifying() {
    let dir = Dir::new("restart");
    let (seen_tx, seen_rx) = mpsc::channel::<Value>();
    let first = {
        let seen_tx = seen_tx.clone();
        Box::new(move |mut socket: Socket, base: String| {
            hello(&mut socket, 5_000);
            seen_tx.send(read_json(&mut socket)).expect("seen");
            dispatch(
                &mut socket,
                7,
                "READY",
                &json!({"session_id": "s-7", "resume_gateway_url": base}),
            );
            // The client stops: it closes with a resumable code (not 1000/1001).
            match socket.read() {
                Ok(Message::Close(Some(frame))) => {
                    seen_tx
                        .send(json!({"close": u16::from(frame.code)}))
                        .expect("seen");
                }
                other => panic!("expected a close frame, got {other:?}"),
            }
        }) as Box<dyn FnOnce(Socket, String) + Send>
    };
    let second = Box::new(move |mut socket: Socket, _base: String| {
        hello(&mut socket, 5_000);
        seen_tx.send(read_json(&mut socket)).expect("seen");
        dispatch(&mut socket, 8, "RESUMED", &json!({}));
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![first, second]);

    let (_, ring) = counter();
    let handle = gateway::start(settings(&url, &dir, 5), ring).expect("start");
    assert_eq!(
        seen_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("identify")["op"],
        json!(2)
    );
    wait_for("connected", || handle.status().connected());
    drop(handle);
    let close = seen_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("close");
    assert_ne!(close["close"], json!(1000));
    assert_ne!(close["close"], json!(1001));

    let (_, ring) = counter();
    let handle = gateway::start(settings(&url, &dir, 5), ring).expect("restart");
    let resume = seen_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("resume");
    assert_eq!(resume["op"], json!(6), "a restart resumes");
    assert_eq!(resume["d"]["session_id"], json!("s-7"));
    assert_eq!(resume["d"]["seq"], json!(7));
    wait_for("resumed", || handle.status().connected());
    assert_eq!(handle.status().identifies(), 0);
    drop(handle);
    server.join().expect("server");
}

#[test]
fn a_disallowed_intent_close_stops_the_gateway_as_a_configuration_error() {
    let dir = Dir::new("intent");
    let script = Box::new(move |mut socket: Socket, _base: String| {
        hello(&mut socket, 5_000);
        let _ = read_json(&mut socket);
        let _ = socket.close(Some(CloseFrame {
            code: CloseCode::Library(4014),
            reason: "Disallowed intent(s).".into(),
        }));
        let _ = socket.flush();
        std::thread::sleep(Duration::from_millis(300));
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![script]);
    let (_, ring) = counter();
    let handle = gateway::start(settings(&url, &dir, 5), ring).expect("start");
    wait_for("fatal", || handle.status().fatal().is_some());
    let (kind, why) = handle.status().fatal().expect("fatal");
    assert_eq!(kind, FatalKind::Configuration);
    assert!(
        why.contains("4014") && why.contains("Message Content"),
        "{why}"
    );
    drop(handle);
    server.join().expect("server");
}

#[test]
fn one_gateway_per_bot_on_a_host() {
    let dir = Dir::new("lock");
    let (seen_tx, seen_rx) = mpsc::channel::<Value>();
    let script = Box::new(move |mut socket: Socket, _base: String| {
        hello(&mut socket, 5_000);
        seen_tx.send(read_json(&mut socket)).expect("seen");
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![script]);
    let (_, ring) = counter();
    let first = gateway::start(settings(&url, &dir, 5), ring.clone()).expect("first");
    let second = gateway::start(settings(&url, &dir, 5), ring.clone());
    let refusal = second.err().expect("the second start is refused");
    assert!(
        refusal.contains("exactly one gateway connection"),
        "{refusal}"
    );
    // The first holds a live connection while the second is refused.
    assert_eq!(
        seen_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("identify")["op"],
        json!(2)
    );
    drop(first);
    server.join().expect("server");
    // Released with the first handle: a later start may take it (and here finds no server,
    // which is a transient failure, not a refusal).
    let third = gateway::start(settings(&url, &dir, 5), ring).expect("lock released");
    drop(third);
}

#[test]
fn a_spent_identify_budget_stops_without_connecting() {
    let dir = Dir::new("budget");
    std::fs::create_dir_all(&dir.0).expect("dir");
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    std::fs::write(
        gateway::session_path(&dir.0, Snowflake::from_u64(BOT)),
        json!({"identifies": [now - 10, now - 20, now - 100_000]}).to_string(),
    )
    .expect("write");
    // Nothing listens here: a connection attempt would be a transient failure, not Budget.
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("ws://{}/", listener.local_addr().expect("addr"));
    drop(listener);
    let (_, ring) = counter();
    // Two IDENTIFYs in the last day (the third is older than 24 hours) meet a budget of 2.
    let handle = gateway::start(settings(&url, &dir, 2), ring).expect("start");
    wait_for("fatal", || handle.status().fatal().is_some());
    assert_eq!(handle.status().fatal().expect("fatal").0, FatalKind::Budget);
    assert_eq!(handle.status().identifies(), 0);
    drop(handle);
}

#[test]
fn a_non_loopback_ws_url_is_refused() {
    let dir = Dir::new("url");
    let (_, ring) = counter();
    let refused = gateway::start(settings("ws://gateway.discord.gg/", &dir, 5), ring);
    assert!(refused.is_err());
}

// ---- Through the plugin ----

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<FakeRest>>);

impl DiscordRest for Shared {
    fn list_messages(
        &mut self,
        channel: Snowflake,
        after: Option<Snowflake>,
        limit: u8,
    ) -> Result<Vec<DiscordMessage>, RestError> {
        self.0
            .lock()
            .expect("fake")
            .list_messages(channel, after, limit)
    }
    fn create_message(
        &mut self,
        channel: Snowflake,
        content: &str,
        reply_to: Option<Snowflake>,
        nonce: &str,
    ) -> Result<Snowflake, RestError> {
        self.0
            .lock()
            .expect("fake")
            .create_message(channel, content, reply_to, nonce)
    }
    fn add_reaction(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
        emoji: &str,
    ) -> Result<(), RestError> {
        self.0
            .lock()
            .expect("fake")
            .add_reaction(channel, message, emoji)
    }
    fn get_message(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
    ) -> Result<DiscordMessage, RestError> {
        self.0.lock().expect("fake").get_message(channel, message)
    }
    fn get_channel(&mut self, channel: Snowflake) -> Result<DiscordChannel, RestError> {
        self.0.lock().expect("fake").get_channel(channel)
    }
    fn create_thread_from_message(
        &mut self,
        channel: Snowflake,
        message: Snowflake,
        name: &str,
    ) -> Result<DiscordChannel, RestError> {
        self.0
            .lock()
            .expect("fake")
            .create_thread_from_message(channel, message, name)
    }
    fn list_active_threads(&mut self, guild: Snowflake) -> Result<Vec<DiscordChannel>, RestError> {
        self.0.lock().expect("fake").list_active_threads(guild)
    }
    fn set_timeout(&mut self, seconds: u32) {
        self.0.lock().expect("fake").set_timeout(seconds);
    }
}

#[test]
fn the_doorbell_makes_the_plugin_poll_at_once_instead_of_at_its_interval() {
    let dir = Dir::new("plugin");
    let token_file = dir.0.join("token.env");
    std::fs::create_dir_all(&dir.0).expect("dir");
    std::fs::write(&token_file, "DISCORD_BOT_TOKEN=test-token\n").expect("token");
    let (post_tx, post_rx) = mpsc::channel::<()>();
    let script = Box::new(move |mut socket: Socket, base: String| {
        hello(&mut socket, 5_000);
        let _ = read_json(&mut socket);
        dispatch(
            &mut socket,
            1,
            "READY",
            &json!({"session_id": "s", "resume_gateway_url": base}),
        );
        // Ring once the test has put a post in the fake REST listing.
        post_rx.recv_timeout(Duration::from_secs(20)).expect("post");
        dispatch(
            &mut socket,
            2,
            "MESSAGE_CREATE",
            &json!({"channel_id": CHANNEL.to_string(), "id": "3"}),
        );
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![script]);

    let shared = Shared::default();
    let message = |id: u64, content: &str| {
        DiscordMessage::new(
            Snowflake::from_u64(id),
            Snowflake::from_u64(CHANNEL),
            Snowflake::from_u64(OWNER),
            content,
            None,
        )
    };
    shared.0.lock().expect("fake").push(message(1, "history"));
    let mut backend = {
        let shared = shared.clone();
        DiscordBackend::new(Box::new(move |_config| {
            Ok(Box::new(shared.clone()) as Box<dyn DiscordRest>)
        }))
    };
    let data = json!({
        "bot_user_id": BOT.to_string(), "host": "newton-fedora",
        "listen_channels": [CHANNEL.to_string()],
        "token_file": token_file.display().to_string(),
        // Without the doorbell the post would wait a full minute.
        "poll_seconds": 60, "heartbeat_seconds": 300,
        "gateway": true, "gateway_url": url, "gateway_state_dir": dir.0.display().to_string(),
        "sweep_seconds": 600,
    });
    let request = SubscribeRequest::new(
        vec![ChannelId::new(CHANNEL.to_string()).expect("channel")],
        vec![SenderId::new(OWNER.to_string()).expect("owner")],
        None,
    )
    .expect("request")
    .with_backend_configuration(
        BackendConfiguration::new(CONFIG_SCHEMA, data.as_object().cloned().expect("object"))
            .expect("configuration"),
    );
    let mut subscription = ChatSubscription::open(&mut backend, &request).expect("open");
    let take = |subscription: &mut ChatSubscription| match subscription.next_item().expect("item") {
        Some(SubscriptionItem::Batch(batch)) => {
            subscription.commit_durable(&batch).expect("commit");
            batch.events()[0].clone()
        }
        other => panic!("expected a batch, got {other:?}"),
    };
    assert_eq!(take(&mut subscription), CommittableEvent::Checkpoint);
    shared
        .0
        .lock()
        .expect("fake")
        .push(message(2, "rung in, not polled in"));
    let started = Instant::now();
    post_tx.send(()).expect("post");
    match take(&mut subscription) {
        CommittableEvent::MessageCreated(created) => {
            assert_eq!(created.text(), "rung in, not polled in");
        }
        other => panic!("expected the post, got {other:?}"),
    }
    let waited = started.elapsed();
    assert!(
        waited < Duration::from_secs(10),
        "delivered after {waited:?}, not at once"
    );
    subscription.close().expect("close");
    server.join().expect("server");
}

#[test]
fn an_unacknowledged_heartbeat_drops_the_connection_and_resumes() {
    let dir = Dir::new("zombie");
    let (seen_tx, seen_rx) = mpsc::channel::<Value>();
    let first = {
        let seen_tx = seen_tx.clone();
        Box::new(move |mut socket: Socket, base: String| {
            hello(&mut socket, 200);
            let _ = read_json(&mut socket);
            dispatch(
                &mut socket,
                1,
                "READY",
                &json!({"session_id": "z", "resume_gateway_url": base}),
            );
            // Never acknowledge a heartbeat: the client must give up on this connection.
            loop {
                let frame = read_json(&mut socket);
                if frame.get("closed").is_some() {
                    seen_tx.send(json!({"dropped": true})).expect("seen");
                    return;
                }
            }
        }) as Box<dyn FnOnce(Socket, String) + Send>
    };
    let second = Box::new(move |mut socket: Socket, _base: String| {
        hello(&mut socket, 5_000);
        seen_tx.send(read_json(&mut socket)).expect("seen");
        dispatch(&mut socket, 2, "RESUMED", &json!({}));
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![first, second]);
    let (_, ring) = counter();
    let handle = gateway::start(settings(&url, &dir, 5), ring).expect("start");
    assert_eq!(
        seen_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("dropped"),
        json!({"dropped": true})
    );
    let resume = seen_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("resume");
    assert_eq!(resume["op"], json!(6), "a zombie connection resumes");
    assert_eq!(resume["d"]["session_id"], json!("z"));
    drop(handle);
    server.join().expect("server");
}

const THREAD_A: u64 = 2_000_000_000_000_000_001;
const THREAD_B: u64 = 2_000_000_000_000_000_002;
const THREAD_OTHER: u64 = 2_000_000_000_000_000_003;
const THREAD_SEEDED: u64 = 2_000_000_000_000_000_004;
const THREAD_SYNCED: u64 = 2_000_000_000_000_000_005;
const THREAD_SYNCED_OTHER: u64 = 2_000_000_000_000_000_006;

/// One thread channel object as the gateway sends it.
fn thread_object(id: u64, parent: u64, archived: bool) -> Value {
    json!({"id": id.to_string(), "parent_id": parent.to_string(), "type": 11,
           "thread_metadata": {"archived": archived}})
}

fn message_create(socket: &mut Socket, seq: u64, channel: u64) {
    dispatch(
        socket,
        seq,
        "MESSAGE_CREATE",
        &json!({"channel_id": channel.to_string(), "id": seq.to_string()}),
    );
}

#[test]
fn thread_posts_ring_for_known_threads_and_never_for_other_parents() {
    let dir = Dir::new("threads");
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let script = Box::new(move |mut socket: Socket, base: String| {
        hello(&mut socket, 60_000);
        let _ = read_json(&mut socket);
        dispatch(
            &mut socket,
            1,
            "READY",
            &json!({"session_id": "t", "resume_gateway_url": base}),
        );
        // Existing thread from GUILD_CREATE, a new one from THREAD_CREATE (which
        // rings), another parent's thread, and two from THREAD_LIST_SYNC, only
        // one of them under the subscribed channel.
        dispatch(
            &mut socket,
            2,
            "GUILD_CREATE",
            &json!({"id": "7", "threads": [thread_object(THREAD_A, CHANNEL, false)]}),
        );
        let mut created = thread_object(THREAD_B, CHANNEL, false);
        created["newly_created"] = json!(true);
        dispatch(&mut socket, 3, "THREAD_CREATE", &created);
        dispatch(
            &mut socket,
            4,
            "THREAD_CREATE",
            &thread_object(THREAD_OTHER, OTHER_CHANNEL, false),
        );
        dispatch(
            &mut socket,
            5,
            "THREAD_LIST_SYNC",
            &json!({"guild_id": "7", "channel_ids": [CHANNEL.to_string()],
                    "threads": [thread_object(THREAD_SYNCED, CHANNEL, false),
                                thread_object(THREAD_SYNCED_OTHER, OTHER_CHANNEL, false)],
                    "members": []}),
        );
        for (seq, channel) in [
            (6, THREAD_A),
            (7, THREAD_B),
            (8, THREAD_SEEDED),
            (9, THREAD_SYNCED),
            (10, THREAD_OTHER),
            (11, THREAD_SYNCED_OTHER),
            (12, OTHER_CHANNEL),
        ] {
            message_create(&mut socket, seq, channel);
        }
        // Deleted thread stops ringing.
        dispatch(
            &mut socket,
            13,
            "THREAD_DELETE",
            &json!({"id": THREAD_B.to_string(), "parent_id": CHANNEL.to_string(), "type": 11}),
        );
        message_create(&mut socket, 14, THREAD_B);
        // Sentinel: a final post in the subscribed channel itself must ring.
        // The heartbeat answer after it proves every frame above was handled,
        // so the exact count below is causal, not a sleep that hopes they were.
        message_create(&mut socket, 15, CHANNEL);
        processed_through(&mut socket, 15);
        done_tx.send(()).expect("done");
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![script]);
    let (rings, ring) = counter();
    let config = settings(&url, &dir, 5);
    // The plugin's REST listing seeds this set on a resumed restart.
    config
        .threads
        .lock()
        .expect("threads")
        .insert(Snowflake::from_u64(THREAD_SEEDED));
    let handle = gateway::start(config, ring).expect("start");
    done_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("every frame processed");
    assert_eq!(
        rings.load(Ordering::SeqCst),
        7,
        "READY, THREAD_CREATE, the four known-thread posts and the sentinel; \
         other-parent, other-channel and deleted threads never ring"
    );
    drop(handle);
    server.join().expect("server");
}

#[test]
fn an_archived_thread_stops_ringing_until_it_is_unarchived() {
    let dir = Dir::new("thread-archive");
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let script = Box::new(move |mut socket: Socket, base: String| {
        hello(&mut socket, 60_000);
        let _ = read_json(&mut socket);
        dispatch(
            &mut socket,
            1,
            "READY",
            &json!({"session_id": "a", "resume_gateway_url": base}),
        );
        dispatch(
            &mut socket,
            2,
            "THREAD_CREATE",
            &thread_object(THREAD_A, CHANNEL, false),
        );
        message_create(&mut socket, 3, THREAD_A);
        // Archiving removes it without ringing, and a post in it stays silent.
        dispatch(
            &mut socket,
            4,
            "THREAD_UPDATE",
            &thread_object(THREAD_A, CHANNEL, true),
        );
        message_create(&mut socket, 5, THREAD_A);
        // Unarchiving relearns it and rings (it may hold unseen posts), and its
        // next post rings again.
        dispatch(
            &mut socket,
            6,
            "THREAD_UPDATE",
            &thread_object(THREAD_A, CHANNEL, false),
        );
        message_create(&mut socket, 7, THREAD_A);
        message_create(&mut socket, 8, CHANNEL);
        processed_through(&mut socket, 8);
        done_tx.send(()).expect("done");
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![script]);
    let (rings, ring) = counter();
    let handle = gateway::start(settings(&url, &dir, 5), ring).expect("start");
    done_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("every frame processed");
    assert_eq!(
        rings.load(Ordering::SeqCst),
        6,
        "READY, create, first post, unarchive, its post and the sentinel; \
         neither the archive nor the archived post rings"
    );
    drop(handle);
    server.join().expect("server");
}

#[test]
fn an_invalid_session_reidentifies_or_resumes_as_discord_says() {
    let dir = Dir::new("op9");
    let (seen_tx, seen_rx) = mpsc::channel::<Value>();
    let first = {
        let seen_tx = seen_tx.clone();
        Box::new(move |mut socket: Socket, base: String| {
            hello(&mut socket, 5_000);
            seen_tx.send(read_json(&mut socket)).expect("seen");
            dispatch(
                &mut socket,
                1,
                "READY",
                &json!({"session_id": "s9", "resume_gateway_url": base}),
            );
            send(&mut socket, &json!({"op": 9, "d": false}));
            let _ = read_json(&mut socket);
        }) as Box<dyn FnOnce(Socket, String) + Send>
    };
    let second = {
        let seen_tx = seen_tx.clone();
        Box::new(move |mut socket: Socket, base: String| {
            hello(&mut socket, 5_000);
            seen_tx.send(read_json(&mut socket)).expect("seen");
            dispatch(
                &mut socket,
                2,
                "READY",
                &json!({"session_id": "s10", "resume_gateway_url": base}),
            );
            send(&mut socket, &json!({"op": 9, "d": true}));
            let _ = read_json(&mut socket);
        }) as Box<dyn FnOnce(Socket, String) + Send>
    };
    let third = Box::new(move |mut socket: Socket, _base: String| {
        hello(&mut socket, 5_000);
        seen_tx.send(read_json(&mut socket)).expect("seen");
        dispatch(&mut socket, 3, "RESUMED", &json!({}));
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![first, second, third]);
    let (_, ring) = counter();
    let handle = gateway::start(settings(&url, &dir, 5), ring).expect("start");
    let frames: Vec<Value> = (0..3)
        .map(|_| {
            seen_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("frame")
        })
        .collect();
    assert_eq!(frames[0]["op"], json!(2));
    assert_eq!(frames[1]["op"], json!(2), "op 9 false identifies again");
    assert_eq!(frames[2]["op"], json!(6), "op 9 true resumes");
    assert_eq!(frames[2]["d"]["session_id"], json!("s10"));
    drop(handle);
    server.join().expect("server");
}

#[test]
fn an_invalid_session_before_hello_resumes_or_reidentifies_as_discord_says() {
    let dir = Dir::new("op9-early");
    let (seen_tx, seen_rx) = mpsc::channel::<Value>();
    let first = {
        let seen_tx = seen_tx.clone();
        Box::new(move |mut socket: Socket, base: String| {
            hello(&mut socket, 60_000);
            seen_tx.send(read_json(&mut socket)).expect("seen");
            dispatch(
                &mut socket,
                1,
                "READY",
                &json!({"session_id": "s-early", "resume_gateway_url": base}),
            );
            send(&mut socket, &json!({"op": 7, "d": null}));
            let _ = read_json(&mut socket);
        }) as Box<dyn FnOnce(Socket, String) + Send>
    };
    // Op 9 before HELLO, resumable: the saved session must survive it.
    let second = Box::new(move |mut socket: Socket, _base: String| {
        send(&mut socket, &json!({"op": 9, "d": true}));
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let third = {
        let seen_tx = seen_tx.clone();
        Box::new(move |mut socket: Socket, _base: String| {
            hello(&mut socket, 60_000);
            seen_tx.send(read_json(&mut socket)).expect("seen");
            dispatch(&mut socket, 2, "RESUMED", &json!({}));
            send(&mut socket, &json!({"op": 7, "d": null}));
            let _ = read_json(&mut socket);
        }) as Box<dyn FnOnce(Socket, String) + Send>
    };
    // Op 9 before HELLO, not resumable: the session must be forgotten.
    let fourth = Box::new(move |mut socket: Socket, _base: String| {
        send(&mut socket, &json!({"op": 9, "d": false}));
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let fifth = Box::new(move |mut socket: Socket, base: String| {
        hello(&mut socket, 60_000);
        seen_tx.send(read_json(&mut socket)).expect("seen");
        dispatch(
            &mut socket,
            3,
            "READY",
            &json!({"session_id": "s-new", "resume_gateway_url": base}),
        );
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![first, second, third, fourth, fifth]);
    let (_, ring) = counter();
    let handle = gateway::start(settings(&url, &dir, 5), ring).expect("start");
    let frames: Vec<Value> = (0..3)
        .map(|_| {
            seen_rx
                .recv_timeout(Duration::from_secs(10))
                .expect("frame")
        })
        .collect();
    assert_eq!(frames[0]["op"], json!(2));
    assert_eq!(frames[1]["op"], json!(6), "pre-HELLO op 9 true resumes");
    assert_eq!(frames[1]["d"]["session_id"], json!("s-early"));
    assert_eq!(frames[1]["d"]["seq"], json!(1));
    assert_eq!(
        frames[2]["op"],
        json!(2),
        "pre-HELLO op 9 false identifies again"
    );
    drop(handle);
    server.join().expect("server");
}

#[test]
fn a_reconnect_before_hello_is_honoured_at_once() {
    let dir = Dir::new("op7-early");
    let first = Box::new(move |mut socket: Socket, _base: String| {
        send(&mut socket, &json!({"op": 7, "d": null}));
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let second = Box::new(move |mut socket: Socket, base: String| {
        hello(&mut socket, 5_000);
        let _ = read_json(&mut socket);
        dispatch(
            &mut socket,
            1,
            "READY",
            &json!({"session_id": "e", "resume_gateway_url": base}),
        );
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![first, second]);
    let (_, ring) = counter();
    let handle = gateway::start(settings(&url, &dir, 5), ring).expect("start");
    wait_for("connected after early op 7", || handle.status().connected());
    drop(handle);
    server.join().expect("server");
}

#[test]
fn repeated_invalid_sessions_are_paced_ever_more_slowly() {
    let dir = Dir::new("op9-pacing");
    let (seen_tx, seen_rx) = mpsc::channel::<(Instant, Value)>();
    // Three sessions refused with op 9 false and no READY, then one that connects. Each
    // refusal forgets the session, so each reconnect IDENTIFYs again: the run that used to
    // repeat every 500 ms until the budget was spent.
    let mut scripts: Vec<Box<dyn FnOnce(Socket, String) + Send>> = (0..3)
        .map(|_| {
            let seen_tx = seen_tx.clone();
            Box::new(move |mut socket: Socket, _base: String| {
                hello(&mut socket, 60_000);
                let identify = read_json(&mut socket);
                seen_tx.send((Instant::now(), identify)).expect("seen");
                send(&mut socket, &json!({"op": 9, "d": false}));
                let _ = read_json(&mut socket);
            }) as Box<dyn FnOnce(Socket, String) + Send>
        })
        .collect();
    scripts.push(Box::new(move |mut socket: Socket, base: String| {
        hello(&mut socket, 60_000);
        let identify = read_json(&mut socket);
        seen_tx.send((Instant::now(), identify)).expect("seen");
        dispatch(
            &mut socket,
            1,
            "READY",
            &json!({"session_id": "s-paced", "resume_gateway_url": base}),
        );
        let _ = read_json(&mut socket);
    }));
    let (url, server) = server(scripts);
    let (_, ring) = counter();
    let handle = gateway::start(settings(&url, &dir, 10), ring).expect("start");
    let seen: Vec<(Instant, Value)> = (0..4)
        .map(|_| {
            seen_rx
                .recv_timeout(Duration::from_secs(15))
                .expect("identify")
        })
        .collect();
    assert!(
        seen.iter().all(|(_, frame)| frame["op"] == json!(2)),
        "every refused session identifies again: {seen:?}"
    );
    // Lower bounds only: the client pauses at least the delay after each refusal, so a
    // loaded host can only stretch a gap, never shrink it under the delay it must show.
    for (gap, least) in seen
        .windows(2)
        .map(|pair| pair[1].0.duration_since(pair[0].0))
        .zip([
            Duration::from_millis(500),
            Duration::from_secs(1),
            Duration::from_secs(2),
        ])
    {
        assert!(
            gap >= least,
            "a reconnect gap of {gap:?} is under {least:?}"
        );
    }
    wait_for("connected after the refusals", || {
        handle.status().connected()
    });
    assert_eq!(handle.status().identifies(), 4);
    drop(handle);
    server.join().expect("server");
}

#[test]
fn an_authentication_close_stops_the_gateway_as_a_configuration_error() {
    let dir = Dir::new("auth");
    let script = Box::new(move |mut socket: Socket, _base: String| {
        hello(&mut socket, 5_000);
        let _ = read_json(&mut socket);
        let _ = socket.close(Some(CloseFrame {
            code: CloseCode::Library(4004),
            reason: "Authentication failed.".into(),
        }));
        let _ = socket.flush();
        std::thread::sleep(Duration::from_millis(300));
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![script]);
    let (_, ring) = counter();
    let handle = gateway::start(settings(&url, &dir, 5), ring).expect("start");
    wait_for("fatal", || handle.status().fatal().is_some());
    let (kind, why) = handle.status().fatal().expect("fatal");
    assert_eq!(kind, FatalKind::Configuration);
    assert!(why.contains("4004"), "{why}");
    drop(handle);
    server.join().expect("server");
}

#[test]
fn the_doorbell_delivers_a_native_thread_post_without_waiting_for_the_sweep() {
    let dir = Dir::new("plugin-thread");
    let token_file = dir.0.join("token.env");
    std::fs::create_dir_all(&dir.0).expect("dir");
    std::fs::write(&token_file, "DISCORD_BOT_TOKEN=test-token\n").expect("token");
    let thread = 200_u64;
    let (ready_tx, ready_rx) = mpsc::channel::<()>();
    let (post_tx, post_rx) = mpsc::channel::<()>();
    let script = Box::new(move |mut socket: Socket, base: String| {
        hello(&mut socket, 60_000);
        let _ = read_json(&mut socket);
        dispatch(
            &mut socket,
            1,
            "READY",
            &json!({"session_id": "s", "resume_gateway_url": base}),
        );
        // READY rings too. Its heartbeat answer proves that ring has been set
        // before the test goes on; nothing else is sent until the thread post.
        processed_through(&mut socket, 1);
        ready_tx.send(()).expect("ready");
        post_rx.recv_timeout(Duration::from_secs(20)).expect("post");
        dispatch(
            &mut socket,
            2,
            "MESSAGE_CREATE",
            &json!({"channel_id": thread.to_string(), "id": "3"}),
        );
        let _ = read_json(&mut socket);
    }) as Box<dyn FnOnce(Socket, String) + Send>;
    let (url, server) = server(vec![script]);
    let shared = Shared::default();
    let msg = |id: u64, channel: u64, content: &str| {
        DiscordMessage::new(
            Snowflake::from_u64(id),
            Snowflake::from_u64(channel),
            Snowflake::from_u64(OWNER),
            content,
            None,
        )
    };
    {
        let mut fake = shared.0.lock().expect("fake");
        fake.push(msg(1, CHANNEL, "history"));
        fake.add_channel(Snowflake::from_u64(CHANNEL), Some(Snowflake::from_u64(7)));
        fake.add_thread(Snowflake::from_u64(thread), Snowflake::from_u64(CHANNEL));
    }
    let mut backend = {
        let shared = shared.clone();
        DiscordBackend::new(Box::new(move |_config| {
            Ok(Box::new(shared.clone()) as Box<dyn DiscordRest>)
        }))
    };
    let data = json!({
        "bot_user_id": BOT.to_string(), "host": "test-host",
        "listen_channels": [CHANNEL.to_string()],
        "token_file": token_file.display().to_string(),
        "poll_seconds": 60, "heartbeat_seconds": 300,
        "gateway": true, "gateway_url": url, "gateway_state_dir": dir.0.display().to_string(),
        "sweep_seconds": 600,
    });
    let request = SubscribeRequest::new(
        vec![ChannelId::new(CHANNEL.to_string()).expect("channel")],
        vec![SenderId::new(OWNER.to_string()).expect("owner")],
        None,
    )
    .expect("request")
    .with_backend_configuration(
        BackendConfiguration::new(CONFIG_SCHEMA, data.as_object().cloned().expect("object"))
            .expect("configuration"),
    );
    let mut subscription = ChatSubscription::open(&mut backend, &request).expect("open");
    let take = |subscription: &mut ChatSubscription| match subscription.next_item().expect("item") {
        Some(SubscriptionItem::Batch(batch)) => {
            subscription.commit_durable(&batch).expect("commit");
            batch.events()[0].clone()
        }
        other => panic!("expected a batch, got {other:?}"),
    };
    assert_eq!(take(&mut subscription), CommittableEvent::Checkpoint);
    ready_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("READY processed, its ring set");
    // One poll first: it lists active threads and seeds the doorbell. The driver
    // takes any pending ring before it polls, and READY's is provably already set
    // (above) while the script sends nothing more yet, so this take consumes it
    // and the poll then schedules the next sweep 600 s out. No READY ring can be
    // left over to explain the thread post's delivery below.
    shared
        .0
        .lock()
        .expect("fake")
        .push(msg(2, CHANNEL, "seed the thread set"));
    match take(&mut subscription) {
        CommittableEvent::MessageCreated(created) => {
            assert_eq!(created.text(), "seed the thread set")
        }
        other => panic!("expected the channel post, got {other:?}"),
    }
    shared
        .0
        .lock()
        .expect("fake")
        .push(msg(3, thread, "thread post rung in"));
    let started = Instant::now();
    post_tx.send(()).expect("post");
    match take(&mut subscription) {
        CommittableEvent::MessageCreated(created) => {
            assert_eq!(created.text(), "thread post rung in")
        }
        other => panic!("expected the thread post, got {other:?}"),
    }
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "thread post waited {:?}, not the doorbell",
        started.elapsed()
    );
    subscription.close().expect("close");
    server.join().expect("server");
}
