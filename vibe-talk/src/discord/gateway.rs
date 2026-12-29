//! Discord Gateway v10 delivers creates; REST continues to reconcile and fill history.
//! See <https://docs.discord.com/developers/events/gateway> and
//! <https://docs.discord.com/developers/topics/threads>.

use std::collections::HashMap;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{self, Instant};
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::WebSocketStream;

use super::http::{native_membership, parse_message};
use crate::config::{ProviderKind, Secret};
use crate::model::{ChannelId, UserId};
use crate::state::AppState;
use crate::threads::ThreadApi;

const GATEWAY: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
const GUILDS: u32 = 1 << 0;
const GUILD_MESSAGES: u32 = 1 << 9;
const MESSAGE_CONTENT: u32 = 1 << 15;
const IO_TIMEOUT: Duration = Duration::from_secs(15);
const READY_TIMEOUT: Duration = Duration::from_secs(60);
const MIN_RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(60);

/// Start one Gateway connection per native Discord provider after its startup checks.
pub fn start(state: &AppState, cache_wait: Duration) {
    for provider in &state.config.providers {
        if !state.providers.uses_discord_gateway(&provider.key) {
            continue;
        }
        let ProviderKind::Discord(discord) = &provider.kind else {
            continue;
        };
        let state = state.clone();
        let provider = provider.key.clone();
        let token = discord.bot_token.clone();
        let threads = discord.thread_api == ThreadApi::Native;
        tokio::spawn(async move {
            if !state.startup_probe.ready().await {
                return;
            }
            state.message_cache.first_checks(cache_wait).await;
            run(&state, &provider, &token, threads).await;
        });
    }
}

#[derive(Default)]
struct Session {
    resume: Option<Resume>,
    sequence: Option<u64>,
    threads: HashMap<String, ThreadRoute>,
}

struct Resume {
    id: String,
    url: String,
}

struct ThreadRoute {
    guild: String,
    parent: String,
    /// The name Discord holds for the thread, where the sync carried one
    /// (`#3470`). A forum thread's root usually isn't its title, so this
    /// is the only evidence a Gateway reply can class from until a summary
    /// read fills the copy.
    name: Option<String>,
}

#[derive(Deserialize)]
struct Packet {
    op: u8,
    t: Option<String>,
    s: Option<u64>,
    #[serde(default)]
    d: Value,
}

async fn run(state: &AppState, provider: &str, token: &Secret, threads: bool) {
    let mut session = Session::default();
    let mut retry = MIN_RETRY;
    tracing::info!(
        provider,
        threads,
        "Discord Gateway starting; configured REST readers remain active"
    );
    loop {
        let started = Instant::now();
        let url = session
            .resume
            .as_ref()
            .map_or(GATEWAY, |resume| &resume.url);
        let dial = time::timeout(IO_TIMEOUT, tokio_tungstenite::connect_async(url)).await;
        if !matches!(&dial, Ok(Ok(_))) && retry >= 4 * MIN_RETRY && session.resume.is_some() {
            session = Session::default();
            tracing::warn!(
                provider,
                "Discord Gateway resume endpoint unreachable; starting a new session"
            );
        }
        let result = match dial {
            Ok(Ok((mut socket, _))) => {
                connection(&mut socket, &mut session, state, provider, token, threads).await
            }
            Ok(Err(error)) => Err(error.into()),
            Err(_) => Err(anyhow!("WebSocket connection timed out")),
        };
        match result {
            Ok(()) => return, // Discord sent a close code that forbids reconnect.
            Err(error) => {
                if started.elapsed() >= READY_TIMEOUT {
                    retry = MIN_RETRY;
                }
                tracing::warn!(provider, %error, retry_secs = retry.as_secs(),
                    "Discord Gateway push unavailable; relying on REST while reconnecting");
            }
        }
        time::sleep(retry).await;
        retry = (retry * 2).min(MAX_RETRY);
    }
}

async fn connection<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    session: &mut Session,
    state: &AppState,
    provider: &str,
    token: &Secret,
    threads: bool,
) -> Result<()> {
    let first = time::timeout(IO_TIMEOUT, receive(socket))
        .await
        .context("waiting for Gateway Hello")??;
    let (Some(hello), _) = first else {
        return disconnected(session, provider, first.1);
    };
    let interval_ms = hello.d["heartbeat_interval"]
        .as_u64()
        .filter(|ms| (1..=120_000).contains(ms));
    let Some(interval_ms) = interval_ms.filter(|_| hello.op == 10) else {
        bail!("expected a Discord Gateway Hello with a heartbeat interval");
    };
    let period = Duration::from_millis(interval_ms);
    let mut random = [0; 4];
    getrandom::fill(&mut random).map_err(|_| anyhow!("could not randomize Gateway heartbeat"))?;
    let jitter = f64::from(u32::from_ne_bytes(random)) / (f64::from(u32::MAX) + 1.0);
    let mut heartbeat = time::interval_at(Instant::now() + period.mul_f64(jitter), period);
    heartbeat.set_missed_tick_behavior(time::MissedTickBehavior::Delay);
    let login = match (&session.resume, session.sequence) {
        (Some(resume), Some(seq)) => json!({"op": 6, "d": {
            "token": token.expose(), "session_id": resume.id, "seq": seq
        }}),
        _ => json!({"op": 2, "d": {
            "token": token.expose(), "intents": GUILDS | GUILD_MESSAGES | MESSAGE_CONTENT,
            "properties": {"os": std::env::consts::OS, "browser": "vibe-talk", "device": "vibe-talk"}
        }}),
    };
    send(socket, login).await?;
    let ready_deadline = time::sleep(READY_TIMEOUT);
    tokio::pin!(ready_deadline);
    let mut ready = false;
    let mut awaiting_ack = false;
    let own_user = super::self_user_id_from_token(token.expose()).map(UserId);
    loop {
        tokio::select! {
            _ = &mut ready_deadline, if !ready => bail!("Gateway did not confirm Identify or Resume"),
            _ = heartbeat.tick() => {
                if awaiting_ack {
                    bail!("Discord Gateway missed a heartbeat acknowledgement");
                }
                send(socket, json!({"op": 1, "d": session.sequence})).await?;
                awaiting_ack = true;
            }
            result = receive(socket) => {
                let (packet, close_code) = result?;
                let Some(packet) = packet else {
                    return disconnected(session, provider, close_code);
                };
                match packet.op {
                    0 => {
                        let event = packet.t.as_deref().context("Gateway dispatch has no event type")?;
                        let seq = packet.s.context("Gateway dispatch has no sequence number")?;
                        match event {
                            "READY" => {
                                session.threads.clear();
                                session.resume = Some(resume_from_ready(&packet.d)?);
                                ready = true;
                                tracing::info!(provider, "Discord Gateway push ready");
                            }
                            "RESUMED" => {
                                ready = true;
                                tracing::info!(provider, "Discord Gateway push resumed");
                            }
                            _ => {
                                dispatch(
                                    session,
                                    state,
                                    provider,
                                    threads,
                                    own_user.as_ref(),
                                    event,
                                    &packet.d,
                                )
                                .await
                            }
                        }
                        session.sequence = Some(seq);
                    }
                    1 => {
                        send(socket, json!({"op": 1, "d": session.sequence})).await?;
                        awaiting_ack = true;
                        heartbeat.reset();
                    }
                    7 => bail!("Discord Gateway requested reconnect"),
                    9 => {
                        if packet.d.as_bool() != Some(true) {
                            *session = Session::default();
                        }
                        bail!("Discord Gateway invalidated the session");
                    }
                    11 => awaiting_ack = false,
                    _ => {}
                }
            }
        }
    }
}

fn disconnected(session: &mut Session, provider: &str, code: Option<u16>) -> Result<()> {
    match code {
        Some(4004 | 4010..=4014) => {
            tracing::error!(provider, code,
                "Discord Gateway rejected the connection; relying on REST. Check the bot token and Message Content Intent");
            return Ok(());
        }
        Some(1000 | 1001 | 4003 | 4007 | 4009) => *session = Session::default(),
        _ => {}
    }
    bail!("Discord Gateway disconnected (close code {code:?})");
}

fn resume_from_ready(data: &Value) -> Result<Resume> {
    let id = data["session_id"]
        .as_str()
        .context("Gateway Ready has no session id")?;
    let address = data["resume_gateway_url"]
        .as_str()
        .context("Gateway Ready has no resume URL")?;
    let mut url = url::Url::parse(address).context("invalid Gateway resume URL")?;
    let discord_gateway = url.host_str().is_some_and(|host| {
        host == "gateway.discord.gg"
            || (host.starts_with("gateway-") && host.ends_with(".discord.gg"))
    });
    if url.scheme() != "wss"
        || !discord_gateway
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        bail!("Gateway Ready supplied an unexpected resume origin");
    }
    url.set_query(Some("v=10&encoding=json"));
    url.set_fragment(None);
    Ok(Resume {
        id: id.to_owned(),
        url: url.into(),
    })
}

async fn receive<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
) -> Result<(Option<Packet>, Option<u16>)> {
    while let Some(frame) = socket.next().await {
        match frame? {
            Frame::Text(text) => return Ok((Some(serde_json::from_str(text.as_str())?), None)),
            Frame::Close(close) => return Ok((None, close.map(|frame| frame.code.into()))),
            Frame::Ping(_) => time::timeout(IO_TIMEOUT, socket.flush()).await??,
            _ => {}
        }
    }
    Ok((None, None))
}

async fn send<S: AsyncRead + AsyncWrite + Unpin>(
    socket: &mut WebSocketStream<S>,
    value: Value,
) -> Result<()> {
    time::timeout(
        IO_TIMEOUT,
        socket.send(Frame::Text(value.to_string().into())),
    )
    .await??;
    Ok(())
}

async fn dispatch(
    session: &mut Session,
    state: &AppState,
    provider: &str,
    threads: bool,
    own_user: Option<&UserId>,
    event: &str,
    data: &Value,
) {
    if event == "MESSAGE_CREATE" {
        publish_message(session, state, provider, threads, own_user, data).await;
    } else if threads {
        match event {
            "GUILD_CREATE" | "THREAD_LIST_SYNC" => {
                let guild = if event == "GUILD_CREATE" {
                    &data["id"]
                } else {
                    &data["guild_id"]
                };
                if let Some(guild) = guild.as_str() {
                    let parents = data["channel_ids"].as_array();
                    session.threads.retain(|_, route| {
                        route.guild != guild
                            || parents.is_some_and(|parents| {
                                !parents.iter().any(|id| id.as_str() == Some(&route.parent))
                            })
                    });
                    if let Some(threads) = data["threads"].as_array() {
                        for thread in threads {
                            track_thread(session, guild, thread);
                        }
                    }
                }
            }
            "THREAD_CREATE" | "THREAD_UPDATE" => {
                if let Some(guild) = data["guild_id"].as_str() {
                    track_thread(session, guild, data);
                }
            }
            "THREAD_DELETE" => {
                if let Some(id) = data["id"].as_str() {
                    session.threads.remove(id);
                }
            }
            "GUILD_DELETE" => session
                .threads
                .retain(|_, route| data["id"].as_str() != Some(&route.guild)),
            "CHANNEL_DELETE" => session
                .threads
                .retain(|_, route| data["id"].as_str() != Some(&route.parent)),
            _ => {}
        }
    }
}

fn track_thread(session: &mut Session, guild: &str, thread: &Value) {
    let (Some(id), Some(parent)) = (thread["id"].as_str(), thread["parent_id"].as_str()) else {
        return;
    };
    if thread["thread_metadata"]["archived"].as_bool() == Some(true) {
        session.threads.remove(id);
    } else {
        let name = thread["name"].as_str().map(str::to_owned);
        if let Some(title) = name.as_deref() {
            crate::short_refs::note_thread_title(parent, id, title);
        }
        session.threads.insert(
            id.to_owned(),
            ThreadRoute {
                guild: guild.to_owned(),
                parent: parent.to_owned(),
                // Every caller hands over the whole channel object —
                // `GUILD_CREATE`, `THREAD_LIST_SYNC`, `THREAD_CREATE` and
                // `THREAD_UPDATE` alike — so the name stays current through
                // a rename rather than standing from the first sync.
                name,
            },
        );
    }
}

async fn publish_message(
    session: &Session,
    state: &AppState,
    provider: &str,
    threads: bool,
    own_user: Option<&UserId>,
    data: &Value,
) {
    let (Some(physical), Some(guild)) = (data["channel_id"].as_str(), data["guild_id"].as_str())
    else {
        return;
    };
    // Type 21 is a pointer to an existing parent message. The server's own dedicated bot posts
    // are published by the send path, with their idempotency key and own-post classification.
    if data["type"].as_u64() == Some(21)
        || own_user.is_some_and(|id| data["author"]["id"].as_str() == Some(id.as_str()))
    {
        return;
    }
    let thread = session
        .threads
        .get(physical)
        .filter(|route| route.guild == guild);
    let parent = thread.map(|route| route.parent.as_str());
    for channel in std::iter::once(physical).chain(parent) {
        let Some(info) = state.channel(channel) else {
            continue;
        };
        if state.providers.key_for(&info.id).as_deref() != Some(provider) {
            continue;
        }
        let mut message = match parse_message(data) {
            Ok(message) => message,
            Err(error) => {
                tracing::warn!(provider, %error, "could not normalize a Discord Gateway message; REST can recover it");
                return;
            }
        };
        let mut reply = false;
        let mut thread_name = None;
        if parent == Some(channel) {
            reply = message.id.as_str() != physical;
            message.thread = Some(native_membership(physical, !reply, None));
            thread_name = thread.and_then(|route| route.name.as_deref());
        } else if thread.is_some() {
            // A thread can also be configured as a standalone channel.
            message.thread = None;
        } else if threads && message.thread.is_none() {
            message.thread = Some(native_membership(message.id.as_str(), true, Some(0)));
        }
        message.channel_id = ChannelId(channel.to_owned());
        crate::ops::stamp(state, std::slice::from_mut(&mut message));
        // `#3470`: a Gateway create is classed before the hub funnel, as
        // an adapter's event and a pushed Slack record already were. The
        // root of a native thread arrives ahead of its replies here, so
        // recording it in this call is what lets a reply the REST poller
        // or a later dispatch brings join its thread, and an owner's reply
        // surfaces that thread at publish time. The name Discord holds
        // rides along where this is the parent channel's copy, since a
        // forum root's own text usually isn't its title and nothing else
        // here can say what the thread is called; a thread configured as
        // its own channel keeps no thread identity at all, as every other
        // surface has it. Awaited in the dispatch loop rather than spawned,
        // because a root and the reply behind it mustn't reach the hub in
        // the other order, and a store that won't answer hands the funnel a
        // publish to hold rather than costing this loop a retry it can't
        // make, since the sequence advances either way.
        let unclassed = crate::ops::prepare_arrival_with_thread_name(
            state,
            crate::auth::Scope::Write,
            &info.id,
            &mut message,
            thread_name,
        )
        .await;
        state.live.publish_gateway_create(
            &info.id,
            message,
            reply,
            crate::store::now_ms(),
            unclassed,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::io::{duplex, DuplexStream};
    use tokio_tungstenite::tungstenite::protocol::Role;

    use super::*;
    use crate::cache::{CacheOptions, MessageCache, Scope};
    use crate::model::MessageId;
    use crate::testing::{self, READ_CHANNEL};

    const PROVIDER: &str = crate::config::LEGACY_DISCORD_PROVIDER_KEY;
    const GUILD: &str = "111111111111111111";
    const EXISTING: &str = "111111111111111112";
    const NEW: &str = "111111111111111113";
    const PRIVATE: &str = "111111111111111114";

    async fn socket_pair() -> (WebSocketStream<DuplexStream>, WebSocketStream<DuplexStream>) {
        let (client, server) = duplex(8192);
        (
            WebSocketStream::from_raw_socket(client, Role::Client, None).await,
            WebSocketStream::from_raw_socket(server, Role::Server, None).await,
        )
    }

    async fn send_event(
        socket: &mut WebSocketStream<DuplexStream>,
        seq: u64,
        kind: &str,
        data: Value,
    ) {
        send(socket, json!({"op": 0, "s": seq, "t": kind, "d": data}))
            .await
            .unwrap();
    }

    fn thread(id: &str, parent: &str) -> Value {
        json!({"id":id, "parent_id":parent, "guild_id":GUILD})
    }

    fn message(id: &MessageId, physical: &str) -> Value {
        json!({
            "id": id.as_str(), "channel_id": physical, "guild_id": GUILD, "type": 0,
            "author": {"id": "111111111111111115", "username": "jules"},
            "timestamp": jiff::Timestamp::now().to_string(), "content": "hi from Discord"
        })
    }

    #[tokio::test]
    async fn gateway_creates_reach_the_live_feed_and_thread_cache_then_resume() {
        let (state, _fake) = testing::state();
        let dir = testing::TempDir::new("discord-gateway");
        let cache = Arc::new(
            MessageCache::open(CacheOptions::new(
                dir.path().join("private").join("cache.sqlite3"),
            ))
            .unwrap(),
        );
        state.message_cache.install(Arc::clone(&cache));
        state.refresh_routes();
        state.message_cache.arm();
        let wait = Duration::from_secs(10);
        assert!(state.message_cache.identities_verified(wait).await);
        let channel = ChannelId(READ_CHANNEL.to_owned());
        let chan = state.message_cache.chan_key(&channel).unwrap();
        let mut subscription = state.live.subscribe(&channel, None);
        let snowflake = (u64::try_from(crate::store::now_ms()).unwrap() - 1_420_070_400_000) << 22;
        let ids: Vec<_> = (0..5)
            .map(|n| MessageId((snowflake + n).to_string()))
            .collect();
        let token = Secret::new("fake-gateway-token");
        let mut session = Session::default();

        let (mut client, mut gateway) = socket_pair().await;
        let play = async {
            send(
                &mut gateway,
                json!({"op":10, "d":{"heartbeat_interval":45_000}}),
            )
            .await
            .unwrap();
            let identify = receive(&mut gateway).await.unwrap().0.unwrap();
            assert_eq!(identify.op, 2);
            assert_eq!(
                identify.d["intents"],
                GUILDS | GUILD_MESSAGES | MESSAGE_CONTENT
            );
            send_event(
                &mut gateway,
                1,
                "READY",
                json!({
                    "session_id":"fake", "resume_gateway_url":"wss://gateway-us-east1-b.discord.gg"
                }),
            )
            .await;
            send_event(
                &mut gateway,
                2,
                "GUILD_CREATE",
                json!({
                    "id":GUILD, "threads":[thread(EXISTING, READ_CHANNEL)]
                }),
            )
            .await;
            send_event(
                &mut gateway,
                3,
                "MESSAGE_CREATE",
                message(&ids[0], READ_CHANNEL),
            )
            .await;
            send_event(
                &mut gateway,
                4,
                "MESSAGE_CREATE",
                message(&ids[1], EXISTING),
            )
            .await;
            send_event(&mut gateway, 5, "THREAD_CREATE", thread(NEW, READ_CHANNEL)).await;
            send_event(&mut gateway, 6, "MESSAGE_CREATE", message(&ids[2], NEW)).await;
            send_event(&mut gateway, 7, "THREAD_LIST_SYNC", json!({
                "guild_id":GUILD, "channel_ids":[READ_CHANNEL], "threads":[thread(PRIVATE, READ_CHANNEL)]
            })).await;
            send_event(
                &mut gateway,
                8,
                "MESSAGE_CREATE",
                message(&ids[3], EXISTING),
            )
            .await;
            send_event(&mut gateway, 9, "MESSAGE_CREATE", message(&ids[4], PRIVATE)).await;
            send(&mut gateway, json!({"op":7})).await.unwrap();
        };
        let (result, ()) = time::timeout(wait, async {
            tokio::join!(
                connection(&mut client, &mut session, &state, PROVIDER, &token, true),
                play
            )
        })
        .await
        .unwrap();
        assert_eq!(
            result.unwrap_err().to_string(),
            "Discord Gateway requested reconnect"
        );

        assert!(cache.barrier_blocking(wait));
        let main = cache.newest(&chan, &Scope::Main, 10).served().unwrap();
        assert_eq!(
            main.iter().map(|row| &row.message.id).collect::<Vec<_>>(),
            [&ids[0]]
        );
        for (scope, id) in [(EXISTING, &ids[1]), (NEW, &ids[2]), (PRIVATE, &ids[4])] {
            let rows = cache
                .newest(&chan, &Scope::Thread(scope.to_owned()), 10)
                .served()
                .unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(&rows[0].message.id, id);
            assert!(
                !rows[0].content_partial,
                "a pushed message was held back as a snippet"
            );
            let arrival = state
                .message_cache
                .arrival(&chan, id.as_str())
                .unwrap()
                .first;
            assert_eq!((arrival.by, arrival.kind), ("push", "rows"));
        }
        for id in [&ids[0], &ids[1], &ids[2], &ids[4]] {
            let event = subscription.receiver.try_recv().unwrap();
            assert_eq!(event.message.channel_id, channel);
            assert_eq!(&event.message.id, id);
        }
        assert!(subscription.receiver.try_recv().is_err());

        let (mut client, mut gateway) = socket_pair().await;
        let resume = async {
            send(
                &mut gateway,
                json!({"op":10, "d":{"heartbeat_interval":45_000}}),
            )
            .await
            .unwrap();
            let login = receive(&mut gateway).await.unwrap().0.unwrap();
            assert_eq!(login.op, 6);
            assert_eq!(login.d["seq"], 9);
            assert_eq!(login.d["session_id"], "fake");
            send_event(
                &mut gateway,
                10,
                "MESSAGE_CREATE",
                message(&ids[4], PRIVATE),
            )
            .await;
            send_event(&mut gateway, 11, "RESUMED", json!({})).await;
            send(&mut gateway, json!({"op":1})).await.unwrap();
            loop {
                let heartbeat = receive(&mut gateway).await.unwrap().0.unwrap();
                assert_eq!(heartbeat.op, 1);
                send(&mut gateway, json!({"op":11})).await.unwrap();
                if heartbeat.d == 11 {
                    break;
                }
            }
            send(&mut gateway, json!({"op":9,"d":false})).await.unwrap();
        };
        let (result, ()) = time::timeout(wait, async {
            tokio::join!(
                connection(&mut client, &mut session, &state, PROVIDER, &token, true),
                resume
            )
        })
        .await
        .unwrap();
        assert!(result.is_err());
        assert!(session.resume.is_none());
        assert!(session.threads.is_empty());
        assert!(
            subscription.receiver.try_recv().is_err(),
            "a replay does not publish twice"
        );
    }

    #[tokio::test]
    async fn a_gateway_root_and_its_reply_arrive_classed() {
        // `#3470`: a native thread's root reaches the Gateway ahead of its
        // replies, and nothing has recorded it when it does. Classing each
        // dispatch before the funnel is what lets the reply behind it join
        // the thread its title proved, with no cache in between.
        let (state, _fake) = testing::state();
        let channel = ChannelId(READ_CHANNEL.to_owned());
        let snowflake = (u64::try_from(crate::store::now_ms()).unwrap() - 1_420_070_400_000) << 22;
        let root = MessageId(snowflake.to_string());
        let answer = MessageId((snowflake + 1).to_string());
        let mut session = Session::default();
        let create = |id: &MessageId, physical: &str, content: &str| {
            json!({
                "id": id.as_str(), "channel_id": physical, "guild_id": GUILD, "type": 0,
                "author": {"id": "111111111111111115", "username": "jules"},
                "timestamp": jiff::Timestamp::now().to_string(), "content": content
            })
        };
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        dispatch(
            &mut session,
            &state,
            PROVIDER,
            true,
            None,
            "MESSAGE_CREATE",
            &create(&root, READ_CHANNEL, &title),
        )
        .await;
        dispatch(
            &mut session,
            &state,
            PROVIDER,
            true,
            None,
            "THREAD_CREATE",
            &thread(root.as_str(), READ_CHANNEL),
        )
        .await;
        dispatch(
            &mut session,
            &state,
            PROVIDER,
            true,
            None,
            "MESSAGE_CREATE",
            &create(&answer, root.as_str(), "the answer"),
        )
        .await;

        let tail = state.live.subscribe(&channel, None).replay;
        assert_eq!(tail.len(), 2, "{tail:?}");
        assert!(
            tail.iter().all(|live| live
                .message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.system.is_some())),
            "a Gateway create reached the hub unclassed: {tail:?}"
        );
    }

    #[tokio::test]
    async fn a_forum_thread_classes_from_the_name_discord_syncs() {
        // `#3470`: a forum root's own text is the question, not the title,
        // so nothing in either copy classes this thread. Every sync
        // carries the whole channel object, though, and the route used to
        // keep the parent and throw the name away, leaving the reply
        // unknown until a summary read filled the copy.
        let (state, _fake) = testing::state();
        let channel = ChannelId(READ_CHANNEL.to_owned());
        let snowflake = (u64::try_from(crate::store::now_ms()).unwrap() - 1_420_070_400_000) << 22;
        let root = MessageId(snowflake.to_string());
        let answer = MessageId((snowflake + 1).to_string());
        let mut session = Session::default();
        let create = |id: &MessageId, content: &str| {
            json!({
                "id": id.as_str(), "channel_id": root.as_str(), "guild_id": GUILD, "type": 0,
                "author": {"id": "111111111111111115", "username": "jules"},
                "timestamp": jiff::Timestamp::now().to_string(), "content": content
            })
        };
        let title = crate::system_threads::glossary_definition_title("2026-12-21");
        dispatch(
            &mut session,
            &state,
            PROVIDER,
            true,
            None,
            "THREAD_CREATE",
            &json!({"id": root.as_str(), "parent_id": READ_CHANNEL, "guild_id": GUILD, "name": title}),
        )
        .await;
        for (id, content) in [(&root, "what does kvm mean"), (&answer, "the answer")] {
            dispatch(
                &mut session,
                &state,
                PROVIDER,
                true,
                None,
                "MESSAGE_CREATE",
                &create(id, content),
            )
            .await;
        }

        let tail = state.live.subscribe(&channel, None).replay;
        assert_eq!(tail.len(), 2, "{tail:?}");
        assert!(
            tail.iter().all(|live| live
                .message
                .thread
                .as_ref()
                .is_some_and(|thread| thread.system.is_some())),
            "a forum thread stayed unknown to the Gateway: {tail:?}"
        );
    }
}
