//! `voice-full-context-restore`: a relayed call's tool results, journalled under a grant the
//! page never sees, restored stale in the next call's profile recap — and none of it when off.

use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{json, Value};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use vibe_talk::store::ConversationId;
use vibe_talk::testing::{READ_TOKEN, WRITE_TOKEN};

#[allow(clippy::result_large_err)]
async fn bridge() -> (String, mpsc::UnboundedReceiver<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("binds");
    let url = format!("ws://{}/ws", listener.local_addr().expect("address"));
    let (seen_tx, seen) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let seen_tx = seen_tx.clone();
            tokio::spawn(async move {
                let mut asked = String::new();
                let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(
                    stream,
                    |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                     response| {
                        asked = request.uri().to_string();
                        Ok(response)
                    },
                )
                .await
                else {
                    return;
                };
                let _ = seen_tx.send(asked);
                let _ = socket
                    .send(Message::Text(r#"{"type":"session_started"}"#.into()))
                    .await;
                while let Some(Ok(_)) = socket.next().await {}
            });
        }
    });
    (url, seen)
}

async fn server(
    tool_results: bool,
) -> (
    String,
    vibe_talk::state::AppState,
    mpsc::UnboundedReceiver<String>,
) {
    let (upstream, seen) = bridge().await;
    let text = vibe_talk::testing::config_toml()
        + &format!(
            "\n[conversation]\nbackend = \"websocket\"\n\
             websocket_url = \"/ws?mode=voice&tools=chat\"\nrelay_upstream = \"{upstream}\"\n\
             [replay]\nenabled = true\nbridge_fetches_profile = true\n\
             tool_results = {tool_results}\n"
        );
    let (state, _chat, _store) = vibe_talk::testing::state_with_store_from_toml(&text);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("binds");
    let address = listener.local_addr().expect("address");
    let app = vibe_talk::http::router(state.clone());
    tokio::spawn(async move { axum::serve(listener, app).await.expect("serves") });
    (format!("http://{address}"), state, seen)
}

/// Open a call as the page does; answers `(conversation, what query reached the bridge)`.
async fn open_call(base: &str, seen: &mut mpsc::UnboundedReceiver<String>) -> (String, String) {
    let body: Value = reqwest::Client::new()
        .get(format!("{base}/api/v1/voice-session"))
        .bearer_auth(WRITE_TOKEN)
        .send()
        .await
        .expect("asks")
        .json()
        .await
        .expect("json");
    let url = body["websocket_url"].as_str().expect("socket url");
    assert!(
        !url.contains("journal="),
        "the page was handed the capability: {url}"
    );
    let conversation = body["conversation_id"]
        .as_str()
        .expect("conversation")
        .to_owned();
    // A page trying to name its own journal.
    let ws = format!(
        "{}{url}&journal=forgedforgedforgedforgedforgedforgedforg",
        base.replacen("http://", "ws://", 1)
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(ws)
        .await
        .expect("relay opens");
    let _ = socket.next().await;
    let asked = seen.recv().await.expect("the bridge was dialed");
    let _ = socket.close(None).await;
    (conversation, asked)
}

async fn mcp(base: &str, token: &str, journal: Option<&str>, name: &str, args: Value) -> Value {
    let mut request = reqwest::Client::new()
        .post(format!("{base}/mcp"))
        .bearer_auth(token)
        .json(&json!({"jsonrpc":"2.0","id":1,"method":"tools/call",
                      "params":{"name":name,"arguments":args}}));
    if let Some(capability) = journal {
        request = request.header(vibe_talk::tool_journal::HEADER, capability);
    }
    request
        .send()
        .await
        .expect("mcp answers")
        .json()
        .await
        .expect("json")
}

async fn recap_profile(base: &str, conversation: &str) -> Value {
    let client = reqwest::Client::new();
    client
        .post(format!("{base}/api/v1/conversations/{conversation}/turns"))
        .bearer_auth(WRITE_TOKEN)
        .json(&json!({"speaker":"you","text":"what channels are there"}))
        .send()
        .await
        .expect("turn");
    let armed: Value = client
        .post(format!("{base}/api/v1/voice-recap"))
        .bearer_auth(WRITE_TOKEN)
        .json(&json!({"conversation_id":conversation,"reason":"reconnect"}))
        .send()
        .await
        .expect("arms")
        .json()
        .await
        .expect("json");
    assert_eq!(armed["armed"], json!(true), "{armed}");
    client
        .get(format!("{base}/api/v1/voice-agent"))
        .bearer_auth(WRITE_TOKEN)
        .send()
        .await
        .expect("profile")
        .json()
        .await
        .expect("json")
}

#[tokio::test]
async fn a_granted_tool_result_is_journalled_restored_stale_and_forgotten_with_its_grant() {
    let (base, state, mut seen) = server(true).await;
    let (conversation, asked) = open_call(&base, &mut seen).await;
    assert!(
        !asked.contains("forged"),
        "the page named its journal: {asked}"
    );
    let capability = asked
        .split("journal=")
        .nth(1)
        .expect("the relay appended its grant")
        .split('&')
        .next()
        .expect("capability")
        .to_owned();
    assert_eq!(capability.len(), 43);

    let listed = mcp(
        &base,
        WRITE_TOKEN,
        Some(&capability),
        "list_channels",
        json!({}),
    )
    .await;
    assert!(listed["result"]["content"][0]["text"]
        .as_str()
        .expect("text")
        .contains("build noise"));
    // Read scope and an unknown grant run unattributed; an error result is journalled.
    mcp(
        &base,
        READ_TOKEN,
        Some(&capability),
        "list_channels",
        json!({}),
    )
    .await;
    mcp(
        &base,
        WRITE_TOKEN,
        Some(&"x".repeat(43)),
        "list_channels",
        json!({}),
    )
    .await;
    mcp(
        &base,
        WRITE_TOKEN,
        Some(&capability),
        "read_page",
        json!({"channel_id":"nope","text":"never kept"}),
    )
    .await;
    let id = ConversationId::parse(&conversation).expect("id");
    let journal = state.store.tool_journal(&id).await.expect("journal");
    assert_eq!(journal.len(), 2, "{journal:?}");
    assert_eq!(journal[0].tool, "list_channels");
    assert!(journal[1].is_error && !journal[1].arguments.contains("never kept"));

    let profile = recap_profile(&base, &conversation).await;
    let prompt = profile["prompt"]["text"].as_str().expect("prompt");
    assert!(prompt.contains("They are STALE"), "{prompt}");
    assert!(
        prompt.contains("tool result list_channels (ok,"),
        "{prompt}"
    );
    assert!(prompt.contains("| "), "{prompt}");
    assert!(prompt.contains("build noise"));
    assert_eq!(
        profile["greeting"],
        json!("Session was disconnected; context restored: 1 line, 4 words, 2 tool results.")
    );

    // Forgetting erases the journal and revokes the grant: the same capability attributes
    // nothing afterwards, and recreates no conversation.
    reqwest::Client::new()
        .delete(format!("{base}/api/v1/conversations/{conversation}"))
        .bearer_auth(WRITE_TOKEN)
        .send()
        .await
        .expect("forgets");
    assert!(state.store.tool_journal(&id).await.expect("j").is_empty());
    mcp(
        &base,
        WRITE_TOKEN,
        Some(&capability),
        "list_channels",
        json!({}),
    )
    .await;
    assert!(state.store.tool_journal(&id).await.expect("j").is_empty());
    assert!(state.store.turns(&id).await.is_err());
}

#[tokio::test]
async fn with_tool_results_off_nothing_is_granted_journalled_or_claimed() {
    let (base, state, mut seen) = server(false).await;
    let (conversation, asked) = open_call(&base, &mut seen).await;
    assert!(!asked.contains("journal="), "{asked}");
    mcp(
        &base,
        WRITE_TOKEN,
        Some(&"x".repeat(43)),
        "list_channels",
        json!({}),
    )
    .await;
    let id = ConversationId::parse(&conversation).expect("id");
    assert!(state.store.tool_journal(&id).await.expect("j").is_empty());
    let profile = recap_profile(&base, &conversation).await;
    assert!(!profile["prompt"]["text"]
        .as_str()
        .expect("prompt")
        .contains("They are STALE"));
    assert_eq!(
        profile["greeting"],
        json!(
            "Session was disconnected; context restored: 1 line, 4 words. \
             Tool results were not restored."
        )
    );
}
