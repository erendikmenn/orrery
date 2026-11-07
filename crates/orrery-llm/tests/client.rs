//! The LLM client against a local fake provider: what it sends, and how
//! it bounds and reports what comes back (timeouts, caps, redirects,
//! rate limits), and the egress policy's refusals, including names that
//! resolve to addresses it refuses.

// Test code: failures panic.
#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::post;
use bytes::Bytes;
use orrery_core::secret::SecretString;
use orrery_llm::{
    CallError, ChatCall, EgressError, EgressPolicy, LlmClient, LlmConfig, Roots, StaticResolver,
    reported_usage,
};
use tokio::io::AsyncReadExt as _;
use url::Url;

const KEY: &str = "sk-fake-provider-key-0123456789";

/// The first byte of a TLS handshake record.
const TLS_HANDSHAKE_RECORD: u8 = 0x16;

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(HeaderMap, Bytes)>>>);

async fn provider(seen: Seen) -> SocketAddr {
    let ok = {
        let seen = seen.clone();
        move |headers: HeaderMap, body: Bytes| {
            let seen = seen.clone();
            async move {
                seen.0.lock().unwrap().push((headers, body));
                (
                    [("content-type", "application/json")],
                    r#"{"choices": [{"message": {"content": "OK"}}], "usage": {"prompt_tokens": 9, "completion_tokens": 1}}"#,
                )
            }
        }
    };
    let app = Router::new()
        .route("/ok/chat/completions", post(ok))
        .route(
            "/slow/chat/completions",
            post(|| async {
                tokio::time::sleep(Duration::from_secs(5)).await;
                "late"
            }),
        )
        .route(
            "/big/chat/completions",
            post(|| async { "x".repeat(2 * 1024 * 1024) }),
        )
        .route(
            "/limited/chat/completions",
            post(|| async {
                (
                    StatusCode::TOO_MANY_REQUESTS,
                    [("retry-after", "7")],
                    r#"{"error": "slow down"}"#,
                )
                    .into_response()
            }),
        )
        .route(
            "/redirect/chat/completions",
            post(|| async {
                (
                    StatusCode::TEMPORARY_REDIRECT,
                    [("location", "http://169.254.169.254/latest/meta-data/")],
                )
                    .into_response()
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

/// A client of local mode reaching the fake provider over http (no
/// roots needed).
fn local_client(config: LlmConfig) -> LlmClient {
    let policy = EgressPolicy::new(&["127.0.0.1".to_owned()], true).unwrap();
    LlmClient::new(policy, config).unwrap()
}

fn call<'a>(
    base: &'a Url,
    key: &'a SecretString,
    headers: &'a BTreeMap<String, String>,
) -> ChatCall<'a> {
    ChatCall {
        base_url: base,
        api_key: key,
        extra_headers: headers,
        body: Bytes::from_static(
            br#"{"model": "m", "messages": [{"role": "user", "content": "hi"}]}"#,
        ),
    }
}

#[tokio::test]
async fn a_call_sends_the_key_headers_and_body_and_reads_the_answer() {
    let seen = Seen::default();
    let addr = provider(seen.clone()).await;
    let client = local_client(LlmConfig::default());
    let base = Url::parse(&format!("http://{addr}/ok/")).unwrap();
    let key = SecretString::new(KEY.to_owned());
    let headers = BTreeMap::from([("X-Title".to_owned(), "orrery".to_owned())]);
    let answer = client
        .chat_completion(call(&base, &key, &headers))
        .await
        .unwrap();
    assert_eq!(answer.status, 200);
    assert_eq!(reported_usage(&answer.body), Some((9, 1)));
    let (sent, body) = seen.0.lock().unwrap().remove(0);
    assert_eq!(sent["authorization"], format!("Bearer {KEY}"));
    assert_eq!(sent["x-title"], "orrery");
    assert_eq!(sent["content-type"], "application/json");
    assert!(sent["user-agent"].to_str().unwrap().starts_with("orrery/"));
    assert!(body.starts_with(br#"{"model": "m""#));
}

#[tokio::test]
async fn answers_are_bounded_and_never_redirected() {
    let addr = provider(Seen::default()).await;
    let client = local_client(LlmConfig {
        timeout: Duration::from_millis(500),
        max_response_bytes: 1024 * 1024,
        ..LlmConfig::default()
    });
    let key = SecretString::new(KEY.to_owned());
    let headers = BTreeMap::new();
    let base = |path: &str| Url::parse(&format!("http://{addr}/{path}")).unwrap();

    let slow = base("slow");
    let err = client
        .chat_completion(call(&slow, &key, &headers))
        .await
        .unwrap_err();
    assert!(matches!(err, CallError::Timeout), "{err}");

    let big = base("big");
    let err = client
        .chat_completion(call(&big, &key, &headers))
        .await
        .unwrap_err();
    assert!(matches!(err, CallError::TooLarge { .. }), "{err}");

    let limited = base("limited");
    let answer = client
        .chat_completion(call(&limited, &key, &headers))
        .await
        .unwrap();
    assert_eq!(answer.status, 429);
    assert_eq!(answer.retry_after, Some(Duration::from_secs(7)));

    // A redirect is answered as it is: the client never goes to its
    // location (here a metadata address).
    let redirect = base("redirect");
    let answer = client
        .chat_completion(call(&redirect, &key, &headers))
        .await
        .unwrap();
    assert_eq!(answer.status, 307);

    // Nothing listens there.
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap()
    };
    let gone = Url::parse(&format!("http://{closed}/ok")).unwrap();
    let err = client
        .chat_completion(call(&gone, &key, &headers))
        .await
        .unwrap_err();
    assert!(matches!(err, CallError::Connect), "{err}");
}

#[tokio::test]
async fn the_policy_refuses_what_resolves_to_private_addresses() {
    let seen = Seen::default();
    let addr = provider(seen.clone()).await;
    let mut answers: HashMap<String, Vec<IpAddr>> = HashMap::new();
    for (host, ip) in [
        ("evil.example", "127.0.0.1"),
        ("metadata.google.internal", "169.254.169.254"),
        ("intranet.example", "10.0.0.7"),
        ("v6.example", "::1"),
    ] {
        answers.insert(host.to_owned(), vec![ip.parse().unwrap()]);
    }
    let client = LlmClient::with_resolver(
        EgressPolicy::new(&[], false).unwrap(),
        LlmConfig::default(),
        Arc::new(StaticResolver(answers)),
        Roots::Empty,
    )
    .unwrap();
    let key = SecretString::new(KEY.to_owned());
    let headers = BTreeMap::new();
    for base in [
        format!("https://evil.example:{}/ok", addr.port()),
        "https://metadata.google.internal/computeMetadata/v1".to_owned(),
        "https://intranet.example/v1".to_owned(),
        "https://v6.example/v1".to_owned(),
        format!("https://127.0.0.1:{}/ok", addr.port()),
        "https://169.254.169.254/latest".to_owned(),
        "https://[::ffff:127.0.0.1]/v1".to_owned(),
    ] {
        let url = Url::parse(&base).unwrap();
        let err = client
            .chat_completion(call(&url, &key, &headers))
            .await
            .unwrap_err();
        assert!(
            matches!(err, CallError::Egress(EgressError::DeniedAddress)),
            "{base}: {err}"
        );
    }
    // Plain http is refused outside local mode, even to a public host.
    let url = Url::parse("http://example.com/v1").unwrap();
    let err = client
        .chat_completion(call(&url, &key, &headers))
        .await
        .unwrap_err();
    assert!(
        matches!(err, CallError::Egress(EgressError::PlainHttp)),
        "{err}"
    );
    // Nothing reached the provider.
    assert!(seen.0.lock().unwrap().is_empty());
}

/// A peer that takes the connection and the `ClientHello` and then says
/// nothing ends the call at the connect deadline, with the total limit
/// far away. The clock is the runtime's paused one, so the promise is
/// about which deadline ends the call, not about how soon a loaded
/// machine runs this thread: with a client that leaves the handshake out
/// of the deadline, the only timer left is the total limit, and the call
/// ends there as a `Timeout`.
#[tokio::test(start_paused = true)]
async fn the_connect_deadline_includes_a_stalled_tls_handshake() {
    const CONNECT: Duration = Duration::from_millis(100);
    const TOTAL: Duration = Duration::from_secs(3_600);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (hello, heard) = std::sync::mpsc::channel();
    let stall = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        hello.send(stream.read_u8().await.unwrap()).unwrap();
        std::future::pending::<()>().await;
    });
    // A paused clock jumps whenever the runtime is idle, except during a
    // blocking task: this one holds it until the handshake has begun, so
    // the deadline can only fire in the handshake. The real time limit
    // bounds a client that never gets there.
    let handshake = tokio::task::spawn_blocking(move || heard.recv_timeout(TOTAL / 60));
    let client = LlmClient::with_resolver(
        EgressPolicy::new(&["127.0.0.1".to_owned()], false).unwrap(),
        LlmConfig {
            connect_timeout: CONNECT,
            timeout: TOTAL,
            max_response_bytes: 1024,
        },
        Arc::new(orrery_llm::SystemResolver),
        Roots::Empty,
    )
    .unwrap();
    let started = tokio::time::Instant::now();
    let answer = client
        .chat_completion(ChatCall {
            base_url: &Url::parse(&format!("https://{address}/v1")).unwrap(),
            api_key: &SecretString::new("fake-stalled-tls".to_owned()),
            extra_headers: &BTreeMap::new(),
            body: Bytes::from_static(b"{}"),
        })
        .await;
    let elapsed = started.elapsed();
    let first_byte = handshake.await.unwrap();
    stall.abort();
    let _ = stall.await;
    assert_eq!(first_byte, Ok(TLS_HANDSHAKE_RECORD));
    assert!(matches!(answer, Err(CallError::Connect)), "{answer:?}");
    assert!(
        (CONNECT..CONNECT * 2).contains(&elapsed),
        "the call ended {elapsed:?} into the paused clock"
    );
}

#[tokio::test]
#[ignore = "ten-second default TLS connect deadline: just security limits"]
async fn lim039_default_connect_deadline_covers_stalled_tls() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let peer = tokio::spawn(async move {
        let (_stream, _) = listener.accept().await.unwrap();
        tokio::time::sleep(Duration::from_secs(15)).await;
    });
    let client = local_client(LlmConfig::default());
    let base = Url::parse(&format!("https://127.0.0.1:{port}/v1")).unwrap();
    let key = SecretString::new(KEY.to_owned());
    let headers = BTreeMap::new();
    let start = std::time::Instant::now();
    let result = client.chat_completion(call(&base, &key, &headers)).await;
    peer.abort();
    let _ = peer.await;
    assert!(matches!(result, Err(CallError::Connect)));
    assert!(start.elapsed() >= Duration::from_secs(10));
    assert!(start.elapsed() < Duration::from_secs(13));
}
