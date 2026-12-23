//! A vendor client the test harness built stays on loopback even where the environment names a
//! proxy. `#359 provider-diagnostics-ids`.
//!
//! A client that honoured `HTTPS_PROXY` would carry its request past the loopback-only resolver,
//! to wherever that proxy reaches. This is its own test binary because it sets the variable, which
//! every client built in the process reads; and it fails without the harness's confinement on any
//! host, network or none, because the proxy here is a loopback listener that counts connections.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use http_body_util::BodyExt as _;
use serde_json::Value;
use tower::ServiceExt as _;
use vibe_talk::providers::ChatRouter;
use vibe_talk::testing::WRITE_TOKEN;

#[path = "held_port/mod.rs"]
mod held_port;

use held_port::HeldClosedPort;

/// Both proxy tests in this binary set proxy environment variables, which
/// every client built in the process reads: they take this lock in turn. The
/// held-port fixture test beside them needs no lock, since a raw TCP connect
/// ignores proxy variables.
static ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn a_client_the_harness_built_never_goes_to_a_proxy_named_in_the_environment() {
    let _env = ENV_LOCK.lock().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let proxy = listener.local_addr().expect("address");
    let connections = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&connections);
    let accepting = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            counted.fetch_add(1, Ordering::SeqCst);
            drop(socket);
        }
    });
    for name in [
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        std::env::remove_var(name);
    }
    for name in ["HTTPS_PROXY", "https_proxy"] {
        std::env::set_var(name, format!("http://{proxy}"));
    }

    // The legacy `[discord]` section names no `api_base`: a real client for the public API.
    let (mut state, _discord, _vendor) =
        vibe_talk::testing::state_from_toml(&vibe_talk::testing::config_toml());
    let router = ChatRouter::from_config(&state.config).expect("providers build");
    state.replace_providers(Arc::new(router));
    let request = Request::builder()
        .method("GET")
        .uri("/api/v1/diagnostics")
        .header("authorization", format!("Bearer {WRITE_TOKEN}"))
        .body(Body::empty())
        .expect("request");
    let response = vibe_talk::http::router(state.clone())
        .oneshot(request)
        .await
        .expect("router responds");
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let body: Value = serde_json::from_slice(&bytes).expect("json");
    accepting.abort();

    assert_eq!(
        connections.load(Ordering::SeqCst),
        0,
        "a request went to the proxy: {body:#}"
    );
    let token = body["checks"]
        .as_array()
        .expect("checks")
        .iter()
        .find(|check| check["id"] == "discord.token")
        .expect("a Discord token check");
    assert!(
        token["summary"]
            .as_str()
            .is_some_and(|summary| summary.contains("never reached")),
        "{token:#}"
    );
}

/// An HTTP fixture that answers every request with `body` and counts how
/// many requests reached it: a forward proxy (answering for the origin) or
/// an origin, depending on the phase.
async fn fixture_server(
    body: &'static str,
) -> (u16, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let port = listener.local_addr().expect("address").port();
    let hits = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&hits);
    let serving = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let hits = Arc::clone(&counted);
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                hits.fetch_add(1, Ordering::SeqCst);
                let reply = format!(
                    "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(reply.as_bytes()).await;
            });
        }
    });
    (port, hits, serving)
}

fn set_proxy_env(proxy: Option<&str>, no_proxy: Option<&str>) {
    for name in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "NO_PROXY",
        "no_proxy",
    ] {
        std::env::remove_var(name);
    }
    if let Some(proxy) = proxy {
        std::env::set_var("HTTPS_PROXY", proxy);
    }
    if let Some(no_proxy) = no_proxy {
        std::env::set_var("NO_PROXY", no_proxy);
    }
}

/// One document fetch through a service built from configuration text and
/// the real process environment, exactly as a server start builds it.
async fn fetch_via_config(text: &str) -> String {
    let env: std::collections::BTreeMap<String, String> = std::env::vars().collect();
    let config =
        vibe_talk::config::Config::from_toml_and_env(text, &env).expect("test config is valid");
    let service = vibe_talk::documents::service_for(&config);
    service.index.apply_message(
        vibe_talk::testing::READ_CHANNEL,
        "1000000000000000999",
        Some(9_000),
        "agent",
        None,
        "https://github.com/octo/widgets/blob/main/docs/report.md",
    );
    service
        .fetch_one("github:octo/widgets@main:docs/report.md")
        .await
        .expect("fetch answers")
        .content
}

/// `#2634 vibe-talk-docs-github-fetch-502`: the documents fetcher routes
/// through the proxy the server environment names, honours `NO_PROXY`, and
/// the `[documents] https_proxy` file setting wins over the environment.
#[tokio::test]
async fn documents_fetches_follow_the_environment_proxy_and_the_file_setting_wins() {
    let _env = ENV_LOCK.lock().await;
    let (proxy_port, proxy_hits, proxy_task) = fixture_server("# Via the proxy\n").await;
    let (origin_port, origin_hits, origin_task) = fixture_server("# From the origin\n").await;
    let proxy = format!("http://127.0.0.1:{proxy_port}");
    let raw = format!("\n[documents]\ngithub_raw_base = \"http://127.0.0.1:{origin_port}\"\n");
    let text = format!("{}{raw}", vibe_talk::testing::config_toml());

    // The environment names the proxy and nothing excludes the origin:
    // the fetch arrives at the proxy, never at the origin.
    set_proxy_env(Some(&proxy), None);
    let content = fetch_via_config(&text).await;
    assert!(content.contains("Via the proxy"), "{content}");
    assert_eq!(
        proxy_hits.load(Ordering::SeqCst),
        1,
        "the proxy saw no fetch"
    );
    assert_eq!(
        origin_hits.load(Ordering::SeqCst),
        0,
        "the fetch went direct"
    );

    // NO_PROXY names the origin: the same fetch bypasses the proxy.
    set_proxy_env(Some(&proxy), Some("127.0.0.1"));
    let content = fetch_via_config(&text).await;
    assert!(content.contains("From the origin"), "{content}");
    assert_eq!(
        proxy_hits.load(Ordering::SeqCst),
        1,
        "NO_PROXY was not honoured"
    );
    assert_eq!(
        origin_hits.load(Ordering::SeqCst),
        1,
        "the bypassed fetch went nowhere"
    );

    // The file setting names a different (working) proxy while the
    // environment names a dead one: the file wins.
    let held = HeldClosedPort::new();
    let dead = format!("http://{}", held.address());
    set_proxy_env(Some(&dead), None);
    let text = format!("{text}https_proxy = \"{proxy}\"\n");
    let content = fetch_via_config(&text).await;
    assert!(content.contains("Via the proxy"), "{content}");
    assert_eq!(
        proxy_hits.load(Ordering::SeqCst),
        2,
        "the file proxy saw no fetch"
    );

    set_proxy_env(None, None);
    proxy_task.abort();
    origin_task.abort();
}
