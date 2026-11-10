//! LLM-010: a provider connection consumes exactly the checked DNS answer.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::{Json, Router, routing::post};
use bytes::Bytes;
use orrery_core::secret::SecretString;
use orrery_llm::{
    CallError, ChatCall, EgressError, EgressPolicy, LlmClient, LlmConfig, Resolve, Roots,
};
use serde_json::json;
use url::Url;

#[derive(Debug)]
struct ChangingDns {
    calls: AtomicUsize,
    mixed: bool,
    port: u16,
}

impl Resolve for ChangingDns {
    fn resolve(
        &self,
        host: String,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<IpAddr>>> + Send>> {
        assert_eq!(host, "acceptance.invalid");
        assert_eq!(port, self.port);
        let count = self.calls.fetch_add(1, Ordering::SeqCst);
        let addresses = if self.mixed {
            vec![
                "93.184.215.14".parse().unwrap(),
                "127.0.0.1".parse().unwrap(),
            ]
        } else if count == 0 {
            vec!["127.0.0.1".parse().unwrap()]
        } else {
            // No listener here: a second resolution cannot accidentally succeed.
            vec!["127.0.0.2".parse().unwrap()]
        };
        Box::pin(async move { Ok(addresses) })
    }
}

#[tokio::test]
async fn acceptance_connection_uses_one_dns_answer_and_refuses_mixed_addresses() {
    let seen = Arc::new(AtomicUsize::new(0));
    let requests = Arc::clone(&seen);
    let app = Router::new().route(
        "/chat/completions",
        post(move || {
            requests.fetch_add(1, Ordering::SeqCst);
            async { Json(json!({"choices":[{"message":{"content":"checked-address"}}]})) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let dns = Arc::new(ChangingDns {
        calls: AtomicUsize::new(0),
        mixed: false,
        port,
    });
    let client = LlmClient::with_resolver(
        EgressPolicy::new(&["acceptance.invalid".to_owned()], true).unwrap(),
        LlmConfig {
            timeout: Duration::from_secs(2),
            ..LlmConfig::default()
        },
        dns.clone(),
        Roots::Empty,
    )
    .unwrap();
    let base = Url::parse(&format!("http://acceptance.invalid:{port}")).unwrap();
    let key = SecretString::new("fake-provider-key".to_owned());
    let headers = BTreeMap::new();
    let answer = client
        .chat_completion(ChatCall {
            base_url: &base,
            api_key: &key,
            extra_headers: &headers,
            body: Bytes::from_static(
                br#"{"model":"m","messages":[{"role":"user","content":"OK"}]}"#,
            ),
        })
        .await
        .unwrap();
    assert_eq!(answer.status, 200);
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&answer.body).unwrap(),
        json!({"choices":[{"message":{"content":"checked-address"}}]})
    );
    assert_eq!(dns.calls.load(Ordering::SeqCst), 1);
    assert_eq!(seen.load(Ordering::SeqCst), 1);

    let mixed = Arc::new(ChangingDns {
        calls: AtomicUsize::new(0),
        mixed: true,
        port,
    });
    let guarded = LlmClient::with_resolver(
        EgressPolicy::new(&[], false).unwrap(),
        LlmConfig::default(),
        mixed.clone(),
        Roots::Empty,
    )
    .unwrap();
    let base = Url::parse(&format!("https://acceptance.invalid:{port}")).unwrap();
    let error = guarded
        .chat_completion(ChatCall {
            base_url: &base,
            api_key: &key,
            extra_headers: &headers,
            body: Bytes::from_static(br#"{"model":"m","messages":[]}"#),
        })
        .await
        .unwrap_err();
    assert!(matches!(
        error,
        CallError::Egress(EgressError::DeniedAddress)
    ));
    assert_eq!(mixed.calls.load(Ordering::SeqCst), 1);
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}
