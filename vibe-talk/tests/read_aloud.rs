//! Device speech selection and the provider-independent read-aloud boundary.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode};
use futures_util::{SinkExt as _, StreamExt as _, TryStreamExt as _};
use http_body_util::BodyExt as _;
use serde_json::{json, Value};
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt as _;
use vibe_talk::config::{Config, ReadAloudBackend, ENV_READ_ALOUD_BACKEND};
use vibe_talk::http::router;
use vibe_talk::model::ChannelId;
use vibe_talk::speech::{
    ConversationSpeech, Description, Playback, SessionSetup, Speech, SpeechError, SpeechProvider,
};

/// A scripted `vibe-talk-v1` bridge. Every test counts its accepts, because "one accept" is the
/// observable meaning of "the read reused the session".
mod bridge {
    use futures_util::{SinkExt as _, StreamExt as _};
    use serde_json::{json, Value};
    use tokio_tungstenite::tungstenite::Message;

    pub type Socket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

    pub async fn listen() -> (tokio::net::TcpListener, String) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("binds");
        let url = format!("ws://{}", listener.local_addr().expect("address"));
        (listener, url)
    }

    /// Accept one connection and announce the session.
    pub async fn accept(listener: &tokio::net::TcpListener) -> Socket {
        let (stream, _) = listener.accept().await.expect("accepts");
        let mut socket = tokio_tungstenite::accept_async(stream)
            .await
            .expect("upgrades");
        socket
            .send(Message::Text(r#"{"type":"session_started"}"#.into()))
            .await
            .expect("starts");
        socket
    }

    /// Prove nobody opens another connection: a reconnecting client would be waiting on one.
    pub async fn no_more_connections(listener: &tokio::net::TcpListener) {
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(300), listener.accept())
                .await
                .is_err(),
            "the client opened a second connection"
        );
    }

    /// The next JSON frame the client sent, skipping keepalive control frames.
    pub async fn next_json(socket: &mut Socket) -> Value {
        loop {
            match socket.next().await.expect("a frame").expect("readable") {
                Message::Text(raw) => return serde_json::from_str(raw.as_ref()).expect("JSON"),
                Message::Ping(_) | Message::Pong(_) => {}
                other => panic!("unexpected client frame: {other:?}"),
            }
        }
    }

    /// Read a prompt and check which message it asks for.
    pub async fn expect_prompt(socket: &mut Socket, text: &str) {
        let frame = next_json(socket).await;
        assert_eq!(frame["type"], "prompt", "expected a prompt, got {frame}");
        let prompt = frame["text"].as_str().expect("prompt text");
        assert!(prompt.contains("Read the channel message"), "{prompt}");
        assert!(prompt.contains(text), "wrong prompt: {prompt}");
    }

    pub async fn expect_interrupt(socket: &mut Socket) {
        assert_eq!(
            next_json(socket).await,
            json!({"type": "interrupt"}),
            "the switch did not interrupt the running turn"
        );
    }

    pub async fn pcm(socket: &mut Socket, bytes: &[u8]) {
        socket
            .send(Message::Binary(bytes.to_vec().into()))
            .await
            .expect("audio");
    }

    pub async fn transcript(socket: &mut Socket, text: &str) {
        socket
            .send(Message::Text(
                json!({"type": "transcript", "role": "assistant", "text": text})
                    .to_string()
                    .into(),
            ))
            .await
            .expect("transcript");
    }

    pub async fn complete(socket: &mut Socket, turn: u64, interrupted: bool) {
        let frame = if interrupted {
            json!({"type": "turn_complete", "turn": turn, "interrupted": true})
        } else {
            json!({"type": "turn_complete", "turn": turn})
        };
        socket
            .send(Message::Text(frame.to_string().into()))
            .await
            .expect("turn completes");
    }

    pub async fn error(socket: &mut Socket, message: &str) {
        socket
            .send(Message::Text(
                json!({"type": "error", "message": message})
                    .to_string()
                    .into(),
            ))
            .await
            .expect("error frame");
    }

    /// Speak one whole message: prompt, audio, completion.
    pub async fn serve(socket: &mut Socket, text: &str, audio: &[u8], turn: u64) {
        expect_prompt(socket, text).await;
        pcm(socket, audio).await;
        complete(socket, turn, false).await;
    }
}

fn provider(url: &str) -> ConversationSpeech {
    let config = vibe_talk::config::ConversationConfig {
        backend: vibe_talk::config::ConversationBackend::WebSocket,
        websocket_url: None,
        label: "Test agent".to_owned(),
        ask_before_send: true,
        explicit_send_only: true,
        ..vibe_talk::config::ConversationConfig::default()
    };
    ConversationSpeech::new(&config, Some(url))
}

async fn collect(stream: vibe_talk::speech::SpeechStream) -> Vec<Vec<u8>> {
    stream
        .chunks
        .map_ok(|chunk| chunk.to_vec())
        .try_collect()
        .await
        .expect("streams")
}

#[tokio::test]
async fn conversational_read_aloud_drives_the_provider_neutral_socket_and_returns_wav() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut socket = bridge::accept(&listener).await;
        bridge::serve(&mut socket, "hello from the channel", &[1, 2, 3, 4], 1).await;
    });
    let config = vibe_talk::config::ConversationConfig {
        backend: vibe_talk::config::ConversationBackend::WebSocket,
        websocket_url: Some("ws://127.0.0.1:1/browser-route".to_owned()),
        label: "Test agent".to_owned(),
        ask_before_send: true,
        explicit_send_only: true,
        ..vibe_talk::config::ConversationConfig::default()
    };
    let provider = ConversationSpeech::new(&config, Some(&url));
    assert_eq!(provider.describe().label, "Test agent");
    // `#2053 vibe-talk-pace-has-no-effect`: the cascade's wire carries no
    // rate, so this backend says so and the page greys the Pace controls.
    assert!(
        provider.describe().pacing.is_none(),
        "the conversation backend claims a pace it discards"
    );
    // ...and client-config carries that word.
    let described = serde_json::to_value(provider.describe()).expect("description serializes");
    assert!(
        described.get("pacing").is_some_and(Value::is_null),
        "{described}"
    );
    provider.warm_up().await.expect("warms a ready session");
    let spoken = provider
        .speak_stream("hello from the channel", None)
        .await
        .expect("speaks");
    assert_eq!(spoken.content_type, "audio/wav");
    let session = spoken.session.expect("session facts");
    assert!(session.reused, "the tap did not use the warmed session");
    assert_eq!(
        session.waited,
        SessionSetup::default(),
        "the tap waited for session setup that preparation had already done"
    );
    assert!(
        session.setup.connection > Duration::ZERO,
        "the warmed session's setup was not kept for the observation"
    );
    assert_eq!((session.generation, session.turn), (1, 1));
    assert_eq!(
        &spoken.preamble.as_ref().expect("WAV preamble")[..4],
        b"RIFF",
        "the container header was not separated from real audio"
    );
    assert_eq!(collect(spoken).await, vec![vec![1, 2, 3, 4]]);
    server.await.expect("server exits");
}

#[tokio::test]
async fn two_completed_reads_share_one_session_and_keep_their_audio_separate() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut socket = bridge::accept(&listener).await;
        bridge::serve(&mut socket, "first distinct message", &[1, 1], 1).await;
        bridge::serve(&mut socket, "second distinct message", &[2, 2], 2).await;
        bridge::no_more_connections(&listener).await;
    });
    let provider = provider(&url);
    provider.warm_up().await.expect("warms one session");

    let first = provider
        .speak_stream_for_selection("first distinct message", None, Some("tap-a"))
        .await
        .expect("first read");
    let first_session = first.session.expect("first session");
    assert_eq!(collect(first).await, vec![vec![1, 1]]);
    let second = provider
        .speak_stream_for_selection("second distinct message", None, Some("tap-b"))
        .await
        .expect("second read");
    let second_session = second.session.expect("second session");
    assert_eq!(collect(second).await, vec![vec![2, 2]]);
    assert_eq!(first_session.generation, second_session.generation);
    assert_eq!((first_session.turn, second_session.turn), (1, 2));
    assert!(second_session.reused && !second_session.retried);
    assert_eq!(second_session.waited, SessionSetup::default());
    server.await.expect("one session served both reads");
}

#[tokio::test]
async fn switching_mid_turn_interrupts_and_begins_the_next_read_on_the_same_session() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        // ONE accept: the interrupted read and its replacement must share this session.
        let mut socket = bridge::accept(&listener).await;
        bridge::expect_prompt(&mut socket, "interrupt this message").await;
        bridge::pcm(&mut socket, &[3, 3]).await;
        bridge::transcript(&mut socket, "interrupt this").await;
        bridge::expect_interrupt(&mut socket).await;
        // Output racing with the interrupt still belongs to turn one and must be discarded.
        bridge::pcm(&mut socket, &[9, 9]).await;
        bridge::transcript(&mut socket, "message, late").await;
        bridge::complete(&mut socket, 1, true).await;
        bridge::serve(&mut socket, "clean second message", &[4, 4], 2).await;
        bridge::no_more_connections(&listener).await;
    });
    let provider = provider(&url);

    let mut first = provider
        .speak_stream_for_selection("interrupt this message", None, Some("tap-a"))
        .await
        .expect("starts the first read");
    let first_session = first.session.expect("first session");
    assert_eq!(
        &first.chunks.next().await.expect("a chunk").expect("audio")[..],
        &[3, 3]
    );
    let second = tokio::time::timeout(
        Duration::from_secs(1),
        provider.speak_stream_for_selection("clean second message", None, Some("tap-b")),
    )
    .await
    .expect("the second read did not begin promptly")
    .expect("reuses the interrupted session");
    let second_session = second.session.expect("second session");
    let cut = first
        .chunks
        .next()
        .await
        .expect("the interrupted read ended silently, as if it were complete")
        .expect_err("the interrupted read kept streaming after the switch");
    assert_eq!(cut.code(), "conversation_speech_superseded");
    assert!(first.chunks.next().await.is_none());
    assert_eq!(
        collect(second).await,
        vec![vec![4, 4]],
        "late first-turn audio bled into the second read"
    );
    assert_eq!(
        first_session.generation, second_session.generation,
        "the switch replaced the session"
    );
    assert_eq!((first_session.turn, second_session.turn), (1, 2));
    assert!(second_session.reused && !second_session.retried);
    assert_eq!(second_session.waited, SessionSetup::default());

    // A late request for the superseded selection must not cut off its successor.
    let late = provider
        .speak_stream_for_selection("interrupt this message", None, Some("tap-a"))
        .await
        .expect_err("a superseded selection was read again");
    assert_eq!(late.code(), "conversation_speech_superseded");
    server.await.expect("one session served the switch");
}

#[tokio::test]
async fn a_cancelled_read_is_interrupted_and_the_session_stays_usable() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut socket = bridge::accept(&listener).await;
        bridge::expect_prompt(&mut socket, "a read the reader stops").await;
        bridge::pcm(&mut socket, &[5, 5]).await;
        // The response body going away (the reader pressed stop) is the interrupt signal.
        bridge::expect_interrupt(&mut socket).await;
        bridge::pcm(&mut socket, &[9, 9]).await;
        bridge::complete(&mut socket, 1, true).await;
        bridge::serve(&mut socket, "the next message", &[6, 6], 2).await;
        bridge::no_more_connections(&listener).await;
    });
    let provider = provider(&url);
    let mut first = provider
        .speak_stream("a read the reader stops", None)
        .await
        .expect("first read");
    assert_eq!(
        &first.chunks.next().await.expect("a chunk").expect("audio")[..],
        &[5, 5]
    );
    drop(first);
    let second = provider
        .speak_stream("the next message", None)
        .await
        .expect("second read");
    let session = second.session.expect("session");
    assert_eq!((session.generation, session.turn), (1, 2));
    assert_eq!(collect(second).await, vec![vec![6, 6]]);
    server.await.expect("one session served both");
}

#[tokio::test]
async fn parts_of_one_selection_queue_instead_of_interrupting_each_other() {
    let (listener, url) = bridge::listen().await;
    let (queued_tx, queued_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let mut socket = bridge::accept(&listener).await;
        bridge::expect_prompt(&mut socket, "first part").await;
        bridge::pcm(&mut socket, &[1]).await;
        queued_rx.await.expect("second part requested");
        bridge::pcm(&mut socket, &[1]).await;
        bridge::complete(&mut socket, 1, false).await;
        // The very next frame is the second part's prompt, not an interrupt.
        bridge::serve(&mut socket, "second part", &[2], 2).await;
    });
    let provider = provider(&url);
    let first = provider
        .speak_stream_for_selection("first part", None, Some("row"))
        .await
        .expect("first part");
    let second = tokio::spawn({
        let provider = provider.clone();
        async move {
            provider
                .speak_stream_for_selection("second part", None, Some("row"))
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    queued_tx.send(()).expect("server waiting");
    assert_eq!(collect(first).await, vec![vec![1], vec![1]]);
    let second = second.await.expect("joins").expect("second part");
    assert_eq!(second.session.expect("session").turn, 2);
    assert_eq!(collect(second).await, vec![vec![2]]);
    server.await.expect("server exits");
}

#[tokio::test]
async fn an_old_bridge_that_rejects_interrupt_is_replaced_for_the_next_read() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut old = bridge::accept(&listener).await;
        bridge::expect_prompt(&mut old, "first message").await;
        bridge::pcm(&mut old, &[1, 1]).await;
        bridge::expect_interrupt(&mut old).await;
        // What a bridge that predates `interrupt` answers, leaving the socket open.
        bridge::error(&mut old, "unknown variant `interrupt`").await;
        bridge::pcm(&mut old, &[9, 9]).await;
        let mut fresh = bridge::accept(&listener).await;
        bridge::serve(&mut fresh, "second message", &[2, 2], 1).await;
        drop(old);
    });
    let provider = provider(&url);
    let mut first = provider
        .speak_stream_for_selection("first message", None, Some("tap-a"))
        .await
        .expect("first read");
    assert!(first.chunks.next().await.is_some());
    let second = tokio::time::timeout(
        Duration::from_secs(2),
        provider.speak_stream_for_selection("second message", None, Some("tap-b")),
    )
    .await
    .expect("the switch waited out the interrupt timeout instead of reacting to the error")
    .expect("second read on a fresh session");
    let session = second.session.expect("session");
    assert_eq!((session.generation, session.turn), (2, 1));
    assert!(session.retried && !session.reused);
    assert_eq!(collect(second).await, vec![vec![2, 2]]);
    server.await.expect("server exits");
}

#[tokio::test]
async fn an_unacknowledged_interrupt_is_bounded_and_the_next_read_reconnects() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut silent = bridge::accept(&listener).await;
        bridge::expect_prompt(&mut silent, "first message").await;
        bridge::pcm(&mut silent, &[1, 1]).await;
        bridge::expect_interrupt(&mut silent).await;
        // Never acknowledged.
        let mut fresh = bridge::accept(&listener).await;
        bridge::serve(&mut fresh, "second message", &[2, 2], 1).await;
        drop(silent);
    });
    let provider = provider(&url);
    let mut first = provider
        .speak_stream_for_selection("first message", None, Some("tap-a"))
        .await
        .expect("first read");
    assert!(first.chunks.next().await.is_some());
    let second = tokio::time::timeout(
        Duration::from_secs(6),
        provider.speak_stream_for_selection("second message", None, Some("tap-b")),
    )
    .await
    .expect("the unacknowledged interrupt was not bounded")
    .expect("second read on a fresh session");
    let session = second.session.expect("session");
    assert!(
        session.yielded >= Duration::from_secs(2),
        "yield time did not account for the missing ack: {:?}",
        session.yielded
    );
    assert_eq!(collect(second).await, vec![vec![2, 2]]);
    server.await.expect("server exits");
}

/// One live frame from the superseded turn, sent after a wait.
async fn live_frame(socket: &mut bridge::Socket, wait: Duration) {
    tokio::time::sleep(wait).await;
    let _ = socket.send(Message::Binary(vec![9, 9].into())).await;
}

#[tokio::test]
async fn a_slow_but_live_provider_is_not_killed_during_an_interrupt() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        // ONE accept: frames every 2 s keep the yield alive past the 3 s silence bound.
        let mut socket = bridge::accept(&listener).await;
        bridge::expect_prompt(&mut socket, "interrupt this message").await;
        bridge::pcm(&mut socket, &[3, 3]).await;
        bridge::expect_interrupt(&mut socket).await;
        // Frames every 500 ms for 4 s: past the 3 s silence bound, each well inside it.
        for _ in 0..8 {
            live_frame(&mut socket, Duration::from_millis(500)).await;
        }
        bridge::complete(&mut socket, 1, true).await;
        bridge::serve(&mut socket, "clean second message", &[4, 4], 2).await;
        bridge::no_more_connections(&listener).await;
    });
    let provider = provider(&url);
    let mut first = provider
        .speak_stream_for_selection("interrupt this message", None, Some("tap-a"))
        .await
        .expect("starts the first read");
    assert!(first.chunks.next().await.is_some());
    let first_generation = first.session.expect("first session").generation;
    let second = tokio::time::timeout(
        Duration::from_secs(15),
        provider.speak_stream_for_selection("clean second message", None, Some("tap-b")),
    )
    .await
    .expect("the second read did not begin")
    .expect("reuses the interrupted session");
    let session = second.session.expect("second session");
    assert_eq!(
        session.generation, first_generation,
        "a live provider's session was killed during the interrupt"
    );
    assert!(!session.retried, "the second read was retried: {session:?}");
    assert_eq!(collect(second).await, vec![vec![4, 4]]);
    server.await.expect("one session served the switch");
}

#[tokio::test(start_paused = true)]
async fn a_silent_provider_is_still_killed_during_an_interrupt() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut silent = bridge::accept(&listener).await;
        bridge::expect_prompt(&mut silent, "first message").await;
        bridge::pcm(&mut silent, &[1, 1]).await;
        bridge::expect_interrupt(&mut silent).await;
        // Complete silence: the next connection is the retry on a fresh session.
        let mut fresh = bridge::accept(&listener).await;
        bridge::serve(&mut fresh, "second message", &[2, 2], 1).await;
        drop(silent);
    });
    let provider = provider(&url);
    let mut first = provider
        .speak_stream_for_selection("first message", None, Some("tap-a"))
        .await
        .expect("first read");
    assert!(first.chunks.next().await.is_some());
    let second = tokio::time::timeout(
        Duration::from_secs(30),
        provider.speak_stream_for_selection("second message", None, Some("tap-b")),
    )
    .await
    .expect("the silent interrupt was not bounded")
    .expect("second read on a fresh session");
    let session = second.session.expect("session");
    assert_eq!(session.generation, 2, "the silent session was reused");
    assert!(
        session.retried,
        "the queued read was not retried: {session:?}"
    );
    assert_eq!(collect(second).await, vec![vec![2, 2]]);
    server.await.expect("server exits");
}

#[tokio::test]
async fn live_frames_do_not_extend_an_interrupt_past_the_hard_cap() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut socket = bridge::accept(&listener).await;
        bridge::expect_prompt(&mut socket, "first message").await;
        bridge::pcm(&mut socket, &[1, 1]).await;
        bridge::expect_interrupt(&mut socket).await;
        // Frames every 500 ms for 18 s, never completing: the cap must still kill the session.
        for _ in 0..36 {
            live_frame(&mut socket, Duration::from_millis(500)).await;
        }
        let mut fresh = bridge::accept(&listener).await;
        bridge::serve(&mut fresh, "second message", &[2, 2], 1).await;
        drop(socket);
    });
    let provider = provider(&url);
    let mut first = provider
        .speak_stream_for_selection("first message", None, Some("tap-a"))
        .await
        .expect("first read");
    assert!(first.chunks.next().await.is_some());
    let second = tokio::time::timeout(
        Duration::from_secs(40),
        provider.speak_stream_for_selection("second message", None, Some("tap-b")),
    )
    .await
    .expect("the interrupt was not capped")
    .expect("second read on a fresh session");
    let session = second.session.expect("session");
    assert_eq!(session.generation, 2, "the capped session was reused");
    assert!(
        session.retried,
        "the queued read was not retried: {session:?}"
    );
    assert_eq!(collect(second).await, vec![vec![2, 2]]);
    server.await.expect("server exits");
}

#[tokio::test]
async fn a_socket_that_accepts_the_prompt_and_then_drops_is_retried_once() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut first = bridge::accept(&listener).await;
        // The write succeeded; the read of any reply fails.
        bridge::expect_prompt(&mut first, "retry this prompt").await;
        drop(first);
        let mut second = bridge::accept(&listener).await;
        bridge::serve(&mut second, "retry this prompt", &[9, 8, 7, 6], 1).await;
    });
    let provider = provider(&url);
    provider.warm_up().await.expect("warms the first session");
    let spoken = provider
        .speak_stream("retry this prompt", None)
        .await
        .expect("retries");
    let session = spoken.session.expect("session");
    assert!(session.retried, "the retry was not reported");
    assert_eq!(session.generation, 2);
    assert!(
        session.waited.connection > Duration::ZERO,
        "the replacement connection was not attributed to the playback request"
    );
    assert_eq!(collect(spoken).await, vec![vec![9, 8, 7, 6]]);
    server.await.expect("server exits");
}

#[tokio::test]
async fn a_queued_protocol_error_is_recovered_on_a_fresh_session() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut first = bridge::accept(&listener).await;
        bridge::expect_prompt(&mut first, "recover this prompt").await;
        bridge::error(&mut first, "the provider lost the session").await;
        let mut second = bridge::accept(&listener).await;
        bridge::serve(&mut second, "recover this prompt", &[4, 3], 1).await;
        drop(first);
    });
    let provider = provider(&url);
    provider.warm_up().await.expect("warms the first session");
    let spoken = provider
        .speak_stream("recover this prompt", None)
        .await
        .expect("recovers");
    assert!(spoken.session.expect("session").retried);
    assert_eq!(collect(spoken).await, vec![vec![4, 3]]);
    server.await.expect("server exits");
}

/// `#546 read-aloud-silent-audio`, in `#548 cloud-read-failures`. A turn of silent PCM and a completed
/// turn, as a voice service denied speech access sends, fails the read with its own code after the
/// audio; a turn with speech in it still reads, on the same session.
#[tokio::test]
async fn a_turn_of_silence_fails_the_read_and_a_spoken_one_still_reads() {
    let (listener, url) = bridge::listen().await;
    let speech: Vec<u8> = (0..4_800_i16)
        .flat_map(|at| (if at % 2 == 0 { 3_000_i16 } else { -3_000 }).to_le_bytes())
        .collect();
    let spoken = speech.clone();
    let server = tokio::spawn(async move {
        let mut socket = bridge::accept(&listener).await;
        bridge::serve(&mut socket, "a denied read", &[0; 40_000], 1).await;
        bridge::serve(&mut socket, "a spoken read", &spoken, 2).await;
    });
    let provider = provider(&url);
    let denied = provider
        .speak_stream("a denied read", None)
        .await
        .expect("the silent audio arrives");
    let chunks: Vec<Result<bytes::Bytes, SpeechError>> = denied.chunks.collect().await;
    assert!(
        matches!(chunks.first(), Some(Ok(audio)) if audio.len() == 40_000),
        "{chunks:?}"
    );
    let failure = chunks
        .last()
        .and_then(|last| last.as_ref().err())
        .expect("the read failed after its audio");
    assert_eq!(failure.code(), "conversation_speech_silent");
    let read = provider
        .speak_stream("a spoken read", None)
        .await
        .expect("a spoken read");
    assert_eq!(collect(read).await, vec![speech]);
    server.await.expect("server exits");
}

/// `#548 cloud-read-failures`. A provider's error frame may carry a code (`speech_access_denied`, say);
/// it reaches the caller with the reason, so the page can say the cause in short words.
#[tokio::test]
async fn a_provider_error_code_reaches_the_caller_with_its_reason() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let mut socket = bridge::accept(&listener).await;
            bridge::expect_prompt(&mut socket, "denied prompt").await;
            socket
                .send(Message::Text(
                    json!({"type": "error", "message": "speech access denied", "code": "speech_access_denied"})
                        .to_string()
                        .into(),
                ))
                .await
                .expect("error frame");
        }
    });
    let provider = provider(&url);
    let error = provider
        .speak_stream("denied prompt", None)
        .await
        .expect_err("a read the provider refused twice fails");
    let detail = error.to_string();
    assert!(
        detail.contains("speech access denied") && detail.contains("(speech_access_denied)"),
        "{detail}"
    );
    server.await.expect("server exits");
}

/// The first-audio watchdog used by the tests below, in place of the 15-second default.
const WATCHDOG: Duration = Duration::from_millis(300);

#[tokio::test]
async fn a_switched_read_whose_answer_never_arrives_is_retried_by_the_first_audio_watchdog() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut dropped = bridge::accept(&listener).await;
        bridge::expect_prompt(&mut dropped, "first message").await;
        bridge::pcm(&mut dropped, &[1, 1]).await;
        bridge::expect_interrupt(&mut dropped).await;
        bridge::complete(&mut dropped, 1, true).await;
        bridge::expect_prompt(&mut dropped, "second message").await;
        // B's error (or its whole reply) arrived before B's turn started, and the bridge fenced
        // it off as stale output from A: nothing more is sent for B. The socket stays open and
        // readable, so only a watchdog on the prompt can notice.
        assert_eq!(
            bridge::next_json(&mut dropped).await,
            json!({"type": "quit"}),
            "the watchdog did not close the unanswered session"
        );
        let mut fresh = bridge::accept(&listener).await;
        bridge::serve(&mut fresh, "second message", &[2, 2], 1).await;
        bridge::no_more_connections(&listener).await;
    });
    let provider = provider(&url).with_first_audio_timeout(WATCHDOG);
    let mut first = provider
        .speak_stream_for_selection("first message", None, Some("tap-a"))
        .await
        .expect("first read");
    assert!(first.chunks.next().await.is_some());
    let switched = std::time::Instant::now();
    let second = tokio::time::timeout(
        WATCHDOG + Duration::from_secs(2),
        provider.speak_stream_for_selection("second message", None, Some("tap-b")),
    )
    .await
    .expect("the unanswered prompt was not bounded by the first-audio watchdog")
    .expect("second read retried on a fresh session");
    assert!(
        switched.elapsed() >= WATCHDOG,
        "retried before the watchdog"
    );
    let session = second.session.expect("session");
    assert_eq!((session.generation, session.turn), (2, 1));
    assert!(session.retried && !session.reused);
    assert_eq!(collect(second).await, vec![vec![2, 2]]);
    server.await.expect("server exits");
}

#[tokio::test]
async fn a_switched_read_whose_turn_never_starts_is_retried_on_the_servers_error_and_close() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut fenced = bridge::accept(&listener).await;
        bridge::expect_prompt(&mut fenced, "first message").await;
        bridge::pcm(&mut fenced, &[1, 1]).await;
        bridge::expect_interrupt(&mut fenced).await;
        bridge::complete(&mut fenced, 1, true).await;
        bridge::expect_prompt(&mut fenced, "second message").await;
        // A server's own watchdog for a turn that never started after an interrupt: an explicit
        // error, then the socket closes.
        bridge::error(
            &mut fenced,
            "turn 2 never started after an interrupt; reconnect",
        )
        .await;
        fenced.close(None).await.expect("closes");
        drop(fenced);
        let mut fresh = bridge::accept(&listener).await;
        bridge::serve(&mut fresh, "second message", &[2, 2], 1).await;
        bridge::no_more_connections(&listener).await;
    });
    // The default first-audio watchdog, so only the server's error can explain a prompt retry.
    let provider = provider(&url);
    let mut first = provider
        .speak_stream_for_selection("first message", None, Some("tap-a"))
        .await
        .expect("first read");
    assert!(first.chunks.next().await.is_some());
    let second = tokio::time::timeout(
        Duration::from_secs(2),
        provider.speak_stream_for_selection("second message", None, Some("tap-b")),
    )
    .await
    .expect("the server's error did not end the unanswered read before the client watchdog")
    .expect("second read retried on a fresh session");
    let session = second.session.expect("session");
    assert_eq!((session.generation, session.turn), (2, 1));
    assert!(session.retried && !session.reused);
    assert_eq!(collect(second).await, vec![vec![2, 2]]);
    server.await.expect("server exits");
}

#[tokio::test]
async fn a_prompt_that_never_gets_audio_fails_within_two_first_audio_watchdogs() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let mut silent = bridge::accept(&listener).await;
            bridge::expect_prompt(&mut silent, "unanswered message").await;
            assert_eq!(
                bridge::next_json(&mut silent).await,
                json!({"type": "quit"})
            );
        }
        bridge::no_more_connections(&listener).await;
    });
    let provider = provider(&url).with_first_audio_timeout(WATCHDOG);
    let asked = std::time::Instant::now();
    let error = tokio::time::timeout(
        WATCHDOG * 2 + Duration::from_secs(2),
        provider.speak_stream("unanswered message", None),
    )
    .await
    .expect("an unanswered prompt hung")
    .expect_err("an unanswered prompt succeeded");
    assert!(asked.elapsed() >= WATCHDOG * 2, "gave up before retrying");
    assert_eq!(error.code(), "conversation_speech_timeout");
    server.await.expect("server exits");
}

#[tokio::test]
async fn conversational_read_aloud_reconnects_when_the_warmed_socket_was_reset() {
    #[allow(deprecated)]
    fn abort_on_drop(stream: &tokio::net::TcpStream) {
        // Test-only negative control. A zero linger duration makes the close an immediate reset;
        // it cannot block, which is the hazard behind the API's general deprecation.
        stream
            .set_linger(Some(Duration::ZERO))
            .expect("sets abortive close");
    }

    let (listener, url) = bridge::listen().await;
    let (stale_tx, stale_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let first = bridge::accept(&listener).await;
        abort_on_drop(first.get_ref());
        drop(first);
        stale_tx.send(()).expect("reports stale socket");
        let mut second = bridge::accept(&listener).await;
        bridge::serve(&mut second, "retry this prompt", &[9, 8, 7, 6], 1).await;
    });
    let provider = provider(&url);
    provider.warm_up().await.expect("warms the first session");
    stale_rx.await.expect("first session became stale");
    let spoken = provider
        .speak_stream("retry this prompt", None)
        .await
        .expect("reconnects");
    let session = spoken.session.expect("session");
    assert!(!session.reused, "a reset session was reported as reused");
    assert!(session.waited.connection > Duration::ZERO);
    assert_eq!(collect(spoken).await, vec![vec![9, 8, 7, 6]]);
    server.await.expect("server exits");
}

#[tokio::test]
async fn warm_up_replaces_a_session_the_provider_has_closed() {
    let (listener, url) = bridge::listen().await;
    let (closed_tx, closed_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut first = bridge::accept(&listener).await;
        first
            .send(Message::Close(None))
            .await
            .expect("closes the session");
        // Wait for the client's side of the close, so it has certainly noticed.
        while let Some(Ok(_)) = first.next().await {}
        closed_tx.send(()).expect("reports the close");
        let mut second = bridge::accept(&listener).await;
        bridge::serve(&mut second, "after the replacement", &[5, 4, 3, 2], 1).await;
        bridge::no_more_connections(&listener).await;
    });
    let provider = provider(&url);
    provider.warm_up().await.expect("warms the first session");
    closed_rx.await.expect("the provider closed it");
    provider
        .warm_up()
        .await
        .expect("preparation opens a replacement");
    let spoken = provider
        .speak_stream("after the replacement", None)
        .await
        .expect("reads on the replacement");
    let session = spoken.session.expect("session");
    assert!(
        session.reused,
        "the tap paid for setup preparation should have done"
    );
    assert_eq!((session.generation, session.turn), (2, 1));
    assert_eq!(collect(spoken).await, vec![vec![5, 4, 3, 2]]);
    server.await.expect("server exits");
}

#[tokio::test]
async fn the_buffered_fallback_reuses_the_session_too() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut socket = bridge::accept(&listener).await;
        bridge::serve(&mut socket, "first buffered", &[1, 0], 1).await;
        bridge::serve(&mut socket, "second buffered", &[2, 0], 2).await;
        bridge::no_more_connections(&listener).await;
    });
    let provider = provider(&url);
    for (text, audio) in [("first buffered", [1_u8, 0]), ("second buffered", [2, 0])] {
        let spoken = provider.speak(text, None).await.expect("buffered read");
        assert_eq!(spoken.content_type, "audio/wav");
        assert_eq!(&spoken.audio[..4], b"RIFF");
        assert_eq!(&spoken.audio[44..], &audio);
    }
    server
        .await
        .expect("one session served both buffered reads");
}

#[tokio::test]
async fn a_switch_through_the_audio_route_reports_the_reused_session() {
    let (listener, url) = bridge::listen().await;
    let server = tokio::spawn(async move {
        let mut socket = bridge::accept(&listener).await;
        bridge::expect_prompt(&mut socket, "First routed message").await;
        bridge::pcm(&mut socket, &[1, 1]).await;
        bridge::expect_interrupt(&mut socket).await;
        bridge::complete(&mut socket, 1, true).await;
        bridge::serve(&mut socket, "Second routed message", &[2, 2], 2).await;
        bridge::no_more_connections(&listener).await;
    });
    let (mut state, chat, _elevenlabs) =
        testing::state_from_toml(&testing::config_toml_without_elevenlabs());
    state.speech = Arc::new(provider(&url));
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let first = chat.seed(&channel, "Reader", "First routed message");
    let second = chat.seed(&channel, "Reader", "Second routed message");
    let app = router(state);
    let (status, bytes) = call(
        &app,
        "POST",
        &format!("/api/v1/channels/{READ_CHANNEL}/speech/prepare"),
        Some(json!({"ids": [first.0, second.0]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prepared: Value = serde_json::from_slice(&bytes).expect("prepared");
    let url_for = |id: &str| {
        prepared["prepared"]
            .as_array()
            .expect("prepared list")
            .iter()
            .find(|entry| entry["message_id"] == id)
            .and_then(|entry| entry["url"].as_str())
            .expect("prepared url")
            .to_owned()
    };

    let (status, _headers, _bytes) = call_with_headers(
        &app,
        "GET",
        &format!("{}?selection=not%20valid", url_for(&first.0)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let request = Request::builder()
        .uri(format!("{}?selection=tap-a", url_for(&first.0)))
        .body(Body::empty())
        .expect("request");
    let first_response = app.clone().oneshot(request).await.expect("router");
    assert_eq!(first_response.status(), StatusCode::OK);
    let mut first_body = first_response.into_body();
    let preamble = first_body.frame().await.expect("frame").expect("bytes");
    assert_eq!(&preamble.into_data().expect("data")[..4], b"RIFF");

    let (status, headers, bytes) = call_with_headers(
        &app,
        "GET",
        &format!("{}?selection=tap-b", url_for(&second.0)),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(&bytes[44..], &[2, 2], "the first read's audio bled in");
    let timing = headers["server-timing"].to_str().expect("server timing");
    assert!(
        timing.contains(r#"session;desc="generation=1 turn=2 reused=true""#),
        "{timing}"
    );
    assert!(timing.contains("request_connect;dur=0"), "{timing}");
    server.await.expect("one session served both taps");
}

use vibe_talk::testing::{self, READ_CHANNEL, READ_TOKEN};

async fn call(
    app: &axum::Router,
    method: &str,
    uri: &str,
    payload: Option<Value>,
) -> (StatusCode, Vec<u8>) {
    let (status, _headers, bytes) = call_with_headers(app, method, uri, payload).await;
    (status, bytes)
}

async fn call_with_headers(
    app: &axum::Router,
    method: &str,
    uri: &str,
    payload: Option<Value>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {READ_TOKEN}"))
        .header("content-type", "application/json")
        .body(payload.map_or_else(Body::empty, |value| Body::from(value.to_string())))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("router");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (status, headers, bytes.to_vec())
}

#[test]
fn browser_selection_is_explicit_and_needs_no_elevenlabs_settings() {
    let base = testing::config_toml_without_elevenlabs();
    let default = Config::from_toml_and_env(&base, &BTreeMap::new()).expect("default config");
    assert_eq!(default.read_aloud.backend, ReadAloudBackend::ElevenLabs);

    let browser = format!("{base}\n[read_aloud]\nbackend = 'browser'\n");
    let config = Config::from_toml_and_env(&browser, &BTreeMap::new()).expect("browser config");
    assert_eq!(config.read_aloud.backend, ReadAloudBackend::Browser);
    assert!(config.elevenlabs.api_key.is_none());
    assert!(config.elevenlabs.agent_id.is_none());

    let overridden = Config::from_toml_and_env(
        &browser,
        &BTreeMap::from([(ENV_READ_ALOUD_BACKEND.to_owned(), "elevenlabs".to_owned())]),
    )
    .expect("environment selection");
    assert_eq!(overridden.read_aloud.backend, ReadAloudBackend::ElevenLabs);

    for invalid in ["cloud", "browsre", ""] {
        let text = format!("{base}\n[read_aloud]\nbackend = '{invalid}'\n");
        assert!(Config::from_toml_and_env(&text, &BTreeMap::new()).is_err());
    }
    assert!(Config::from_toml_and_env(
        &base,
        &BTreeMap::from([(ENV_READ_ALOUD_BACKEND.to_owned(), "cloud".to_owned())]),
    )
    .is_err());
}

#[tokio::test]
async fn browser_config_advertises_device_playback_and_never_uses_elevenlabs() {
    let text = format!(
        "{}\n[read_aloud]\nbackend = 'browser'\n",
        testing::config_toml_without_elevenlabs()
    );
    let (state, chat, elevenlabs) = testing::state_from_toml(&text);
    let id = chat.seed(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Reader",
        "Read these words",
    );
    let app = router(state);
    let (status, bytes) = call(&app, "GET", "/api/v1/client-config", None).await;
    assert_eq!(status, StatusCode::OK);
    let config: Value = serde_json::from_slice(&bytes).expect("config");
    assert_eq!(
        config["read_aloud"],
        json!({"backend": "browser", "label": "Device voice", "playback": "browser", "local_only": true,
            "pacing": {"min": 50, "max": 200, "step": 1, "own_max": 200}})
    );
    // `#302 root-is-the-app`. The agent id used to ride here for the older page's hosted widget,
    // the one thing that read it; the app's own provider description carries what it needs.
    assert!(config.get("elevenlabs_agent_id").is_none(), "{config}");

    let (status, bytes) = call(
        &app,
        "GET",
        &format!("/api/v1/channels/{READ_CHANNEL}/messages"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(String::from_utf8_lossy(&bytes).contains("Read these words"));

    // A stale browser that still calls the audio routes receives an actionable answer, rather
    // than spending a vendor request or being told to configure credentials it does not need.
    for (uri, body) in [
        (
            format!("/api/v1/channels/{READ_CHANNEL}/messages/{id}/speak"),
            None,
        ),
        (
            format!("/api/v1/channels/{READ_CHANNEL}/speech/prepare"),
            Some(json!({"ids": [id.0]})),
        ),
    ] {
        let (status, bytes) = call(&app, "POST", &uri, body).await;
        assert_eq!(status, StatusCode::CONFLICT);
        let error: Value = serde_json::from_slice(&bytes).expect("error");
        assert_eq!(error["error"], "browser_speech_required");
        assert!(!String::from_utf8_lossy(&bytes)
            .to_lowercase()
            .contains("elevenlabs"));
    }
    assert!(elevenlabs.requested().is_empty());
    assert!(elevenlabs.spoken().is_empty());
    assert!(elevenlabs.chats().is_empty());
}

struct IndependentSpeech;

#[async_trait::async_trait]
impl SpeechProvider for IndependentSpeech {
    fn describe(&self) -> Description {
        Description {
            backend: "independent",
            label: "Independent voice".to_owned(),
            playback: Playback::Audio,
            local_only: false,
            pacing: Some(vibe_talk::speech::DEVICE_PACING),
            chain: vec![],
        }
    }

    async fn speak(&self, text: &str, _speed: Option<f64>) -> Result<Speech, SpeechError> {
        assert!(
            !text.is_empty(),
            "warming a provider must not synthesize empty text"
        );
        Ok(Speech {
            audio: text.as_bytes().to_vec(),
            content_type: "audio/test".to_owned(),
        })
    }
}

/// `#548 cloud-read-failures`. A voice service that answers with silent audio and then fails the read,
/// naming why, as the private bridge does when speech access is denied; once its access is restored
/// (`restored`), it reads.
#[derive(Default)]
struct DeniedAfterAudio {
    restored: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl SpeechProvider for DeniedAfterAudio {
    fn describe(&self) -> Description {
        Description {
            backend: "denied-test",
            label: "Denied test voice".to_owned(),
            playback: Playback::Audio,
            local_only: false,
            pacing: Some(vibe_talk::speech::DEVICE_PACING),
            chain: vec![],
        }
    }

    async fn speak(&self, _text: &str, _speed: Option<f64>) -> Result<Speech, SpeechError> {
        Err(SpeechError::Backend {
            code: "conversation_speech_error",
            detail: "unused".to_owned(),
        })
    }

    async fn speak_stream_for_selection(
        &self,
        _text: &str,
        _speed: Option<f64>,
        _selection: Option<&str>,
    ) -> Result<vibe_talk::speech::SpeechStream, SpeechError> {
        let restored = self.restored.load(std::sync::atomic::Ordering::SeqCst);
        let chunks: Vec<Result<bytes::Bytes, SpeechError>> = if restored {
            vec![Ok(bytes::Bytes::from(vec![9_u8; 4_800]))]
        } else {
            vec![
            Ok(bytes::Bytes::from(vec![0_u8; 4_800])),
            Err(SpeechError::Backend {
                code: "conversation_speech_error",
                detail: "Denied test voice read-aloud session failed: the agent reported: the speech service \
                         denied access (ACL TIER:example); no audio was produced (speech_access_denied)"
                    .to_owned(),
            }),
        ]
        };
        Ok(vibe_talk::speech::SpeechStream {
            content_type: "audio/wav".to_owned(),
            preamble: None,
            session: None,
            held: false,
            chunks: futures_util::stream::iter(chunks).boxed(),
            voice: None,
        })
    }
}

/// `#548 cloud-read-failures`: a read whose stream fails after its first audio is cut off, and why is
/// kept under its ticket for the page to ask, with no bearer header; a read that did not fail has none.
/// A voice that refuses every read before any audio.
struct RefusedAtOnce;

#[async_trait::async_trait]
impl SpeechProvider for RefusedAtOnce {
    fn describe(&self) -> Description {
        DeniedAfterAudio::default().describe()
    }

    async fn speak(&self, _text: &str, _speed: Option<f64>) -> Result<Speech, SpeechError> {
        Err(SpeechError::Backend {
            code: "elevenlabs_error",
            detail: "elevenlabs returned HTTP 400: invalid speed".to_owned(),
        })
    }

    async fn speak_stream(
        &self,
        text: &str,
        speed: Option<f64>,
    ) -> Result<vibe_talk::speech::SpeechStream, SpeechError> {
        self.speak(text, speed)
            .await
            .map(|_| unreachable!("it refuses"))
    }
}

/// A tunnel puts its own page in place of a 502's body, so the reason is kept where the page asks.
#[tokio::test]
async fn why_a_read_got_no_audio_at_all_is_kept_under_its_ticket() {
    let (mut state, chat, _provider) =
        testing::state_from_toml(&testing::config_toml_without_elevenlabs());
    state.speech = Arc::new(RefusedAtOnce);
    let id = chat.seed(&ChannelId(READ_CHANNEL.to_owned()), "Reader", "Some words");
    let app = router(state);
    let (status, bytes) = call(
        &app,
        "POST",
        &format!("/api/v1/channels/{READ_CHANNEL}/speech/prepare"),
        Some(json!({"ids": [id.0]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prepared: Value = serde_json::from_slice(&bytes).expect("prepared response");
    let url = prepared["prepared"][0]["url"].as_str().expect("ticket");
    let (status, _) = call(&app, "GET", &format!("{url}?reason=autoplay"), None).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let (status, bytes) = call(&app, "GET", &format!("{url}/failure"), None).await;
    assert_eq!(status, StatusCode::OK);
    let why: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(why["error"], "elevenlabs_error");
    assert!(why["detail"]
        .as_str()
        .is_some_and(|detail| detail.contains("invalid speed")));
}

#[tokio::test]
async fn a_working_backup_revokes_fresh_primary_proof_on_both_audio_routes() {
    let (mut state, chat, _) = testing::state_from_toml(&testing::config_toml_without_elevenlabs());
    state.speech = Arc::new(vibe_talk::chain::ChainSpeech::new(vec![
        Arc::new(RefusedAtOnce),
        Arc::new(IndependentSpeech),
    ]));
    let id = chat.seed(&ChannelId(READ_CHANNEL.to_owned()), "Reader", "Backup");
    let counters = state.read_aloud_counters.clone();
    let app = router(state);
    let base = format!("/api/v1/channels/{READ_CHANNEL}");
    let (status, bytes) = call(
        &app,
        "POST",
        &format!("{base}/speech/prepare"),
        Some(json!({"ids": [id.0]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prepared: Value = serde_json::from_slice(&bytes).expect("prepared");
    let url = prepared["prepared"][0]["url"].as_str().expect("ticket");
    let buffered = format!("{base}/messages/{id}/speak");
    for (method, path) in [("GET", url), ("POST", buffered.as_str())] {
        let recent = || counters.spoke_within(vibe_talk::service_health::SPEECH_PROOF);
        counters.answered(Ok(()));
        assert!(recent());
        let (status, body) = call(&app, method, path, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, b"Backup");
        assert!(!recent(), "{method} hid a primary failure");
    }
}

#[tokio::test]
async fn why_a_cut_off_read_failed_is_kept_under_its_ticket() {
    let (mut state, chat, _provider) =
        testing::state_from_toml(&testing::config_toml_without_elevenlabs());
    let voice = Arc::new(DeniedAfterAudio::default());
    state.speech = voice.clone();
    let id = chat.seed(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Reader",
        "Words the voice will not say",
    );
    let counters = state.read_aloud_counters.clone();
    let app = router(state);
    let (status, bytes) = call(
        &app,
        "POST",
        &format!("/api/v1/channels/{READ_CHANNEL}/speech/prepare"),
        Some(json!({"ids": [id.0]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prepared: Value = serde_json::from_slice(&bytes).expect("prepared response");
    let url = prepared["prepared"][0]["url"]
        .as_str()
        .expect("ticket")
        .to_owned();
    let unauthenticated = |method: &str, uri: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .expect("request")
    };

    // Asked before the read: nothing has failed.
    let response = app
        .clone()
        .oneshot(unauthenticated("GET", &format!("{url}/failure")))
        .await
        .expect("router");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // A fresh proof must be revoked when the stream fails, even after a 200.
    counters.answered(Ok(()));
    let recent = || counters.spoke_within(vibe_talk::service_health::SPEECH_PROOF);
    assert!(recent());
    // The read starts, and is cut off after its silent first audio.
    let response = app
        .clone()
        .oneshot(unauthenticated("GET", &url))
        .await
        .expect("router");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(
        response.into_body().collect().await.is_err(),
        "a failed read's body ended cleanly"
    );
    assert!(
        !recent(),
        "the next check must probe after the stream error"
    );

    let response = app
        .clone()
        .oneshot(unauthenticated("GET", &format!("{url}/failure")))
        .await
        .expect("router");
    assert_eq!(response.status(), StatusCode::OK);
    let body = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let why: Value = serde_json::from_slice(&body).expect("json");
    assert_eq!(why["error"], "conversation_speech_error");
    assert!(
        why["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("(speech_access_denied)")),
        "{why}"
    );
    // Per block: the whole message failed, block 0 was never asked for.
    let response = app
        .clone()
        .oneshot(unauthenticated("GET", &format!("{url}/failure?block=0")))
        .await
        .expect("router");
    assert_eq!(response.status(), StatusCode::NOT_FOUND);

    // Access restored within the ticket's life: the same ticket reads again, and what failed the
    // earlier stream no longer answers for it.
    voice
        .restored
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let response = app
        .clone()
        .oneshot(unauthenticated("GET", &url))
        .await
        .expect("router");
    assert_eq!(response.status(), StatusCode::OK);
    assert!(!recent(), "a first chunk alone should not suppress a probe");
    assert!(
        response.into_body().collect().await.is_ok(),
        "the restored read was cut off"
    );
    assert!(
        recent(),
        "complete non-silent speech should suppress the probe"
    );
    let response = app
        .clone()
        .oneshot(unauthenticated("GET", &format!("{url}/failure")))
        .await
        .expect("router");
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "an earlier stream's failure answered for a new one"
    );
}

struct SlowWarmSpeech;

/// Far longer than a preparation takes, so a prepare that waited for it cannot be missed.
const SLOW_WARM_UP: Duration = Duration::from_secs(2);

#[async_trait::async_trait]
impl SpeechProvider for SlowWarmSpeech {
    fn describe(&self) -> Description {
        Description {
            backend: "timed-test",
            label: "Timed test voice".to_owned(),
            playback: Playback::Audio,
            local_only: false,
            pacing: Some(vibe_talk::speech::DEVICE_PACING),
            chain: vec![],
        }
    }

    async fn warm_up(&self) -> Result<(), SpeechError> {
        tokio::time::sleep(SLOW_WARM_UP).await;
        Ok(())
    }

    async fn speak(&self, text: &str, _speed: Option<f64>) -> Result<Speech, SpeechError> {
        Ok(Speech {
            audio: text.as_bytes().to_vec(),
            content_type: "audio/test".to_owned(),
        })
    }
}

/// `#191 read-aloud-first-lag`: the warm-up runs BESIDE the preparation, so neither the prepare
/// response nor the message-preparation phase it reports waits for it. (That only one warm-up runs
/// at a time is in `tests/read_ahead.rs`.)
#[tokio::test]
async fn message_preparation_neither_waits_for_nor_includes_provider_warm_up() {
    let (mut state, chat, _provider) =
        testing::state_from_toml(&testing::config_toml_without_elevenlabs());
    state.speech = Arc::new(SlowWarmSpeech);
    let id = chat.seed(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Reader",
        "A timing-only test message",
    );
    let app = router(state);
    let began = std::time::Instant::now();
    let (status, bytes) = call(
        &app,
        "POST",
        &format!("/api/v1/channels/{READ_CHANNEL}/speech/prepare"),
        Some(json!({"ids": [id.0]})),
    )
    .await;
    let preparation_request_ms = began.elapsed().as_millis();
    assert_eq!(status, StatusCode::OK);
    assert!(
        preparation_request_ms < SLOW_WARM_UP.as_millis() / 2,
        "the prepare took {preparation_request_ms} ms, so it waited for the {SLOW_WARM_UP:?} warm-up"
    );
    let prepared: Value = serde_json::from_slice(&bytes).expect("prepared response");
    let url = prepared["prepared"][0]["url"].as_str().expect("ticket");
    let (status, headers, _bytes) = call_with_headers(&app, "GET", url, None).await;
    assert_eq!(status, StatusCode::OK);
    let timing = headers["server-timing"].to_str().expect("server timing");
    let message_preparation_ms: u128 = timing
        .split(',')
        .find_map(|part| part.trim().strip_prefix("message_prepare;dur="))
        .expect("message preparation phase")
        .parse()
        .expect("numeric duration");
    assert!(
        message_preparation_ms <= preparation_request_ms,
        "message preparation ({message_preparation_ms} ms) outlasted its own {preparation_request_ms} ms request"
    );
}

#[tokio::test]
async fn audio_routes_accept_a_provider_that_has_no_elevenlabs_configuration() {
    let (mut state, chat, elevenlabs) =
        testing::state_from_toml(&testing::config_toml_without_elevenlabs());
    state.speech = Arc::new(IndependentSpeech);
    let id = chat.seed(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Reader",
        "**Speak** this",
    );
    let app = router(state);
    let (status, bytes) = call(&app, "GET", "/api/v1/client-config", None).await;
    assert_eq!(status, StatusCode::OK);
    let config: Value = serde_json::from_slice(&bytes).expect("config");
    assert_eq!(config["read_aloud"]["backend"], "independent");
    assert_eq!(config["read_aloud"]["playback"], "audio");

    let (status, bytes) = call(
        &app,
        "POST",
        &format!("/api/v1/channels/{READ_CHANNEL}/messages/{id}/speak"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(String::from_utf8(bytes).expect("test audio"), "Speak this");

    let (status, bytes) = call(
        &app,
        "POST",
        &format!("/api/v1/channels/{READ_CHANNEL}/speech/prepare"),
        Some(json!({"ids": [id.0]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prepared: Value = serde_json::from_slice(&bytes).expect("prepared");
    let url = prepared["prepared"][0]["url"].as_str().expect("ticket");
    let (status, bytes) = call(&app, "GET", url, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        String::from_utf8(bytes).expect("stream audio"),
        "Speak this"
    );
    assert!(elevenlabs.requested().is_empty());
    assert!(elevenlabs.spoken().is_empty());
}

#[tokio::test]
async fn elevenlabs_audio_failures_keep_their_codes_status_and_redaction() {
    const REJECTED_KEY: &str = "xi-rejected-test-key";
    let config =
        testing::config_toml().replace(vibe_talk::elevenlabs::fake::VALID_API_KEY, REJECTED_KEY);
    let (state, chat, _elevenlabs) = testing::state_from_toml(&config);
    let id = chat.seed(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Reader",
        "Read these words",
    );
    let app = router(state);
    let (status, bytes) = call(&app, "GET", "/api/v1/client-config", None).await;
    assert_eq!(status, StatusCode::OK);
    let config: Value = serde_json::from_slice(&bytes).expect("config");
    assert_eq!(config["read_aloud"]["backend"], "elevenlabs");
    assert_eq!(config["read_aloud"]["playback"], "audio");

    let (status, bytes) = call(
        &app,
        "POST",
        &format!("/api/v1/channels/{READ_CHANNEL}/speech/prepare"),
        Some(json!({"ids": [id.0]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prepared: Value = serde_json::from_slice(&bytes).expect("prepared");
    let url = prepared["prepared"][0]["url"].as_str().expect("ticket");

    for (method, uri) in [
        ("GET", url.to_owned()),
        (
            "POST",
            format!("/api/v1/channels/{READ_CHANNEL}/messages/{id}/speak"),
        ),
    ] {
        let (status, bytes) = call(&app, method, &uri, None).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        let error: Value = serde_json::from_slice(&bytes).expect("error");
        assert_eq!(error["error"], "elevenlabs_error");
        assert!(error["detail"]
            .as_str()
            .expect("detail")
            .contains("HTTP 401"));
        assert!(!String::from_utf8_lossy(&bytes).contains(REJECTED_KEY));
    }
}

/// `#376 read-aloud-blocks`. A message of several blocks is prepared as the blocks the page draws
/// it as, in order, and each block plays on its own from the message's one ticket, said by the same
/// speech rules as the whole. A message of one block is prepared and played exactly as before.
#[tokio::test]
async fn a_message_of_several_blocks_is_prepared_and_played_block_by_block() {
    let (mut state, chat, _elevenlabs) =
        testing::state_from_toml(&testing::config_toml_without_elevenlabs());
    state.speech = Arc::new(IndependentSpeech);
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let long = chat.seed(
        &channel,
        "Reader",
        "Where the run got to.\n\n- the **budget** landed\n- the rewrite is a draft\n  - waiting on review\n\n> nothing failed\n\nThat is all.",
    );
    let short = chat.seed(&channel, "Reader", "one block only");
    let app = router(state);
    let (status, bytes) = call(
        &app,
        "POST",
        &format!("/api/v1/channels/{READ_CHANNEL}/speech/prepare"),
        Some(json!({"ids": [long.0, short.0]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prepared: Value = serde_json::from_slice(&bytes).expect("prepared");
    let blocks: Vec<Value> = prepared["prepared"][0]["blocks"]
        .as_array()
        .expect("blocks")
        .iter()
        .map(|block| json!({"kind": block["kind"], "spoken": block["spoken"]}))
        .collect();
    // `#379 read-aloud-sentences`: and how much each says, which the page times sentences by.
    assert_eq!(
        prepared["prepared"][0]["blocks"][4]["chars"],
        "nothing failed".len()
    );
    assert_eq!(
        Value::Array(blocks),
        json!([
            {"kind": "paragraph", "spoken": true},
            {"kind": "item", "spoken": true},
            {"kind": "item", "spoken": true},
            {"kind": "item", "spoken": true},
            {"kind": "quote", "spoken": true},
            {"kind": "paragraph", "spoken": true},
        ])
    );
    // One block: no list, and the page plays the URL whole, as every page always has.
    assert!(
        prepared["prepared"][1].get("blocks").is_none(),
        "{prepared}"
    );
    let url = prepared["prepared"][0]["url"].as_str().expect("ticket");
    let said = |bytes: Vec<u8>| String::from_utf8(bytes).expect("test audio");
    let mut heard = Vec::new();
    for block in 0..6 {
        let (status, bytes) = call(&app, "GET", &format!("{url}?block={block}"), None).await;
        assert_eq!(status, StatusCode::OK, "block {block}");
        heard.push(said(bytes));
    }
    assert_eq!(
        heard,
        [
            "Where the run got to.",
            "the budget landed",
            "the rewrite is a draft",
            "waiting on review",
            "nothing failed",
            "That is all.",
        ]
    );
    // The whole message still plays from the bare URL, for a page that reads it whole.
    let (status, bytes) = call(&app, "GET", url, None).await;
    assert_eq!(status, StatusCode::OK);
    let whole = said(bytes);
    assert!(
        whole.starts_with("Where the run got to.") && whole.ends_with("That is all."),
        "{whole}"
    );
    let (status, bytes) = call(&app, "GET", &format!("{url}?block=6"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).expect("error")["error"],
        "unknown_speech_block"
    );
    let short_url = prepared["prepared"][1]["url"].as_str().expect("ticket");
    let (status, bytes) = call(&app, "GET", &format!("{short_url}?block=0"), None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a message of one block is its own block 0"
    );
    assert_eq!(said(bytes), "one block only");
    let (status, _bytes) = call(&app, "GET", &format!("{short_url}?block=1"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// `#683 elevenlabs-credits`. Jumping back in a message plays the audio already paid for: however
/// often, and also after the page has prepared the message again. Another speed is other audio, and
/// erasing the store drops what was held.
#[tokio::test]
async fn jumping_back_in_a_message_buys_nothing() {
    let (state, chat, elevenlabs) = testing::state_from_toml(&testing::config_toml());
    let id = chat.seed(
        &ChannelId(READ_CHANNEL.to_owned()),
        "Reader",
        "First part.\n\nSecond part.\n\nThird part.",
    );
    let app = router(state);
    let prepare = |speed: f64| {
        let (app, id) = (app.clone(), id.0.clone());
        async move {
            let (status, bytes) = call(
                &app,
                "POST",
                &format!("/api/v1/channels/{READ_CHANNEL}/speech/prepare"),
                Some(json!({"ids": [id], "speed": speed})),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let prepared: Value = serde_json::from_slice(&bytes).expect("prepared");
            prepared["prepared"][0]["url"]
                .as_str()
                .expect("ticket")
                .to_owned()
        }
    };
    let play = |url: String, block: usize, reason: &'static str| {
        let app = app.clone();
        async move {
            let uri = format!("{url}?block={block}&selection={reason}{block}&reason={reason}");
            let (status, bytes) = call(&app, "GET", &uri, None).await;
            assert_eq!(status, StatusCode::OK, "{reason} to block {block}");
            bytes
        }
    };
    let bought = || elevenlabs.spoken().concat().chars().count();

    let url = prepare(1.0).await;
    let mut first = Vec::new();
    for block in 0..3 {
        first.push(play(url.clone(), block, "tap").await);
    }
    let paid = bought();
    assert_eq!(paid, "First part.Second part.Third part.".len());

    for block in [1, 0] {
        assert_eq!(play(url.clone(), block, "jump").await, first[block]);
    }
    let again = prepare(1.0).await;
    assert_ne!(again, url);
    assert_eq!(play(again, 2, "tap").await, first[2]);
    assert_eq!(bought(), paid, "a repeat was paid for");

    let faster = prepare(1.1).await;
    play(faster, 0, "tap").await;
    assert_eq!(
        bought(),
        paid + "First part.".len(),
        "another speed is other audio"
    );

    let url = prepare(1.0).await;
    let erase = Request::builder()
        .method("DELETE")
        .uri("/api/v1/storage")
        .header("authorization", format!("Bearer {}", testing::WRITE_TOKEN))
        .body(Body::empty())
        .expect("request");
    let erased = app.clone().oneshot(erase).await.expect("router");
    assert_eq!(erased.status(), StatusCode::OK);
    play(url, 0, "jump").await;
    assert_eq!(
        bought(),
        paid + 2 * "First part.".len(),
        "erased audio was still held"
    );
}

/// `#2625 vibe-talk-read-aloud-block0-asked-twice`. A speech request may name why the page
/// asks (a gesture, a resume, a view switch, a retry, autoplay), for the request's log line;
/// a request without one, as every older page sends, still plays; one that is not a short
/// slug is refused before anything is spoken.
#[tokio::test]
async fn a_speech_request_names_why_it_asks() {
    let (mut state, chat, _elevenlabs) =
        testing::state_from_toml(&testing::config_toml_without_elevenlabs());
    state.speech = Arc::new(IndependentSpeech);
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let id = chat.seed(&channel, "Reader", "one block only");
    let app = router(state);
    let (status, bytes) = call(
        &app,
        "POST",
        &format!("/api/v1/channels/{READ_CHANNEL}/speech/prepare"),
        Some(json!({"ids": [id.0]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prepared: Value = serde_json::from_slice(&bytes).expect("prepared");
    let url = prepared["prepared"][0]["url"].as_str().expect("ticket");
    for reason in ["tap", "jump", "resume", "view-switch", "retry", "autoplay"] {
        let (status, _bytes) = call(&app, "GET", &format!("{url}?reason={reason}"), None).await;
        assert_eq!(status, StatusCode::OK, "reason {reason} was refused");
    }
    let (status, _bytes) = call(&app, "GET", url, None).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a request naming no reason was refused"
    );
    let long = "x".repeat(33);
    for bad in ["", "HasCaps", "has.dot", long.as_str()] {
        let (status, bytes) = call(&app, "GET", &format!("{url}?reason={bad}"), None).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "reason {bad:?} was accepted"
        );
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).expect("error")["error"],
            "bad_request"
        );
    }
}

/// `#486 read-aloud-pieces`. A paragraph of typed "•" bullets is prepared as one piece per bullet
/// line, each naming the drawn block it is a piece of, and plays without its bullet; a block that
/// fits in one piece is listed as one piece of one.
#[tokio::test]
async fn a_paragraph_of_typed_bullets_is_prepared_and_played_piece_by_piece() {
    let (mut state, chat, _elevenlabs) =
        testing::state_from_toml(&testing::config_toml_without_elevenlabs());
    state.speech = Arc::new(IndependentSpeech);
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let bulleted = chat.seed(
        &channel,
        "Reader",
        "Settings sync is live:\n• Every setting is stored.\n• Screen and keys stays per-device.\nKnown limits: none yet.\n\nThat is all.",
    );
    let app = router(state);
    let (status, bytes) = call(
        &app,
        "POST",
        &format!("/api/v1/channels/{READ_CHANNEL}/speech/prepare"),
        Some(json!({"ids": [bulleted.0]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prepared: Value = serde_json::from_slice(&bytes).expect("prepared");
    let pieces: Vec<Value> = prepared["prepared"][0]["blocks"]
        .as_array()
        .expect("blocks")
        .iter()
        .map(|block| json!([block["element"], block["piece"], block["pieces"]]))
        .collect();
    // Under the soft single-newline rule (`markdown-tables-render`) the typed bullets are list
    // items and the line after them a paragraph of its own, so each is a block, read whole; under
    // the hard rule they were lines of one paragraph, read as its four pieces. Heard the same.
    assert_eq!(
        Value::Array(pieces),
        json!([[0, 0, 1], [1, 0, 1], [2, 0, 1], [3, 0, 1], [4, 0, 1]]),
        "{prepared}"
    );
    let url = prepared["prepared"][0]["url"].as_str().expect("ticket");
    let mut heard = Vec::new();
    for block in 0..5 {
        let (status, bytes) = call(&app, "GET", &format!("{url}?block={block}"), None).await;
        assert_eq!(status, StatusCode::OK, "block {block}");
        heard.push(String::from_utf8(bytes).expect("test audio"));
    }
    assert_eq!(
        heard,
        [
            "Settings sync is live:",
            "Every setting is stored.",
            "Screen and keys stays per-device.",
            "Known limits: none yet.",
            "That is all.",
        ]
    );
}

/// `#847 read-aloud-table-rows`. A table is prepared a piece for each row under its header, the pieces
/// naming the one drawn table, and each row plays left to right, every cell labelled with its header.
#[tokio::test]
async fn a_table_is_prepared_and_played_a_row_at_a_time() {
    let (mut state, chat, _elevenlabs) =
        testing::state_from_toml(&testing::config_toml_without_elevenlabs());
    state.speech = Arc::new(IndependentSpeech);
    let channel = ChannelId(READ_CHANNEL.to_owned());
    let tabled = chat.seed(
        &channel,
        "Reader",
        "Where the lanes are:\n\n| Lane | Status | Owner |\n|---|---|---|\n| one | open | alice |\n| two | closed | bob |",
    );
    let app = router(state);
    let (status, bytes) = call(
        &app,
        "POST",
        &format!("/api/v1/channels/{READ_CHANNEL}/speech/prepare"),
        Some(json!({"ids": [tabled.0]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let prepared: Value = serde_json::from_slice(&bytes).expect("prepared");
    let pieces: Vec<Value> = prepared["prepared"][0]["blocks"]
        .as_array()
        .expect("blocks")
        .iter()
        .map(|block| {
            json!([
                block["kind"],
                block["element"],
                block["piece"],
                block["pieces"]
            ])
        })
        .collect();
    assert_eq!(
        Value::Array(pieces),
        json!([
            ["paragraph", 0, 0, 1],
            ["table", 1, 0, 2],
            ["table", 1, 1, 2]
        ]),
        "{prepared}"
    );
    let url = prepared["prepared"][0]["url"].as_str().expect("ticket");
    let mut heard = Vec::new();
    for block in 0..3 {
        let (status, bytes) = call(&app, "GET", &format!("{url}?block={block}"), None).await;
        assert_eq!(status, StatusCode::OK, "block {block}");
        heard.push(String::from_utf8(bytes).expect("test audio"));
    }
    assert_eq!(
        heard,
        [
            "Where the lanes are:",
            "Lane: one. Status: open. Owner: alice.",
            "Lane: two. Status: closed. Owner: bob.",
        ]
    );
}
