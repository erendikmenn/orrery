//! System trust is needed only when opening HTTPS connections. Plain HTTP
//! and client construction never touch the platform trust store. Successful
//! loads are shared across clients; failures are retryable and fail closed.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::Uri;
use hyper_rustls::{HttpsConnector, MaybeHttpsStream};
use hyper_util::client::legacy::connect::Connection;
use rustls::{ClientConfig, RootCertStore};
use tower_service::Service;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// Which roots an HTTPS connection trusts.
#[derive(Clone, Debug)]
pub enum Roots {
    /// The system's trust store, loaded lazily on the blocking pool.
    Native,
    /// Explicit roots (an empty store rejects every TLS certificate).
    Custom(Arc<RootCertStore>),
}

/// A successful load is cached; a failed load leaves the cache empty. The
/// blocking lock deliberately covers loading, even when the async caller
/// times out: cancellation cannot start overlapping platform reads.
struct TrustCache(Mutex<Option<Arc<RootCertStore>>>);

impl TrustCache {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }

    fn load(
        &self,
        loader: impl FnOnce() -> io::Result<RootCertStore>,
    ) -> io::Result<Arc<RootCertStore>> {
        let mut cached = self
            .0
            .lock()
            .map_err(|_| io::Error::other("trust cache poisoned"))?;
        if let Some(roots) = cached.as_ref() {
            return Ok(Arc::clone(roots));
        }
        let roots = Arc::new(loader()?);
        *cached = Some(Arc::clone(&roots));
        Ok(roots)
    }
}

static NATIVE: TrustCache = TrustCache::new();
// Wait asynchronously before allocating a blocking task. If a request
// times out during a platform read, that task keeps the permit until it
// finishes; subsequent callers neither overlap it nor occupy blocking
// threads waiting for its lock.
static NATIVE_LOADING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

fn load_native() -> io::Result<RootCertStore> {
    let loaded = rustls_native_certs::load_native_certs();
    let mut roots = RootCertStore::empty();
    let (added, _) = roots.add_parsable_certificates(loaded.certs);
    if added == 0 {
        return Err(io::Error::other(
            "no native root CA certificates could be loaded",
        ));
    }
    Ok(roots)
}

/// A hyper connector that defers root loading until an HTTPS connection.
/// The connect deadline covers root loading, DNS/TCP and the TLS handshake.
/// The inner connector retains DNS and egress policy control.
#[derive(Clone, Debug)]
pub struct LazyHttpsConnector<T> {
    inner: T,
    roots: Roots,
    http2: bool,
    connect_timeout: Duration,
}

impl<T> LazyHttpsConnector<T> {
    /// Wraps a TCP connector without loading roots or opening a connection.
    pub const fn new(inner: T, roots: Roots, http2: bool, connect_timeout: Duration) -> Self {
        Self {
            inner,
            roots,
            http2,
            connect_timeout,
        }
    }
}

impl<T> Service<Uri> for LazyHttpsConnector<T>
where
    T: Service<Uri> + Clone + Send + 'static,
    T::Response: Connection + hyper::rt::Read + hyper::rt::Write + Send + Unpin + 'static,
    T::Future: Send + 'static,
    T::Error: Into<BoxError>,
{
    type Response = MaybeHttpsStream<T::Response>;
    type Error = BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, BoxError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        if uri.scheme_str() == Some("http") {
            let connected = self.inner.call(uri);
            return Box::pin(async move {
                Ok(MaybeHttpsStream::Http(connected.await.map_err(Into::into)?))
            });
        }
        if uri.scheme_str() != Some("https") {
            return Box::pin(async {
                Err(io::Error::other("unsupported or missing URI scheme").into())
            });
        }
        // Move the ready service into the future, leaving its clone for the
        // next poll_ready (a clone need not retain readiness).
        let replacement = self.inner.clone();
        let inner = std::mem::replace(&mut self.inner, replacement);
        let roots = self.roots.clone();
        let http2 = self.http2;
        let timeout = self.connect_timeout;
        Box::pin(async move {
            tokio::time::timeout(timeout, async move {
                let roots = match roots {
                    Roots::Native => {
                        let permit = NATIVE_LOADING.acquire().await?;
                        tokio::task::spawn_blocking(move || {
                            let _permit = permit;
                            NATIVE.load(load_native)
                        })
                        .await??
                    }
                    Roots::Custom(roots) => roots,
                };
                let mut config = ClientConfig::builder_with_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .with_safe_default_protocol_versions()?
                .with_root_certificates(roots)
                .with_no_client_auth();
                if http2 {
                    config.alpn_protocols.push(b"h2".to_vec());
                }
                config.alpn_protocols.push(b"http/1.1".to_vec());
                HttpsConnector::from((inner, Arc::new(config)))
                    .call(uri)
                    .await
            })
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "HTTPS connection timed out"))?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyper_util::client::legacy::connect::HttpConnector;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn failed_loads_are_retried_and_success_is_shared() {
        let cache = TrustCache::new();
        assert!(
            cache
                .load(|| Err(io::Error::other("transient platform failure")))
                .is_err()
        );
        let roots = cache.load(|| Ok(RootCertStore::empty())).unwrap();
        let same = cache.load(|| panic!("success must be cached")).unwrap();
        assert!(Arc::ptr_eq(&roots, &same));
    }

    #[test]
    fn concurrent_clients_load_only_once() {
        let cache = TrustCache::new();
        let calls = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..16 {
                scope.spawn(|| {
                    cache
                        .load(|| {
                            calls.fetch_add(1, Ordering::SeqCst);
                            Ok(RootCertStore::empty())
                        })
                        .unwrap();
                });
            }
        });
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn http_does_not_load_native_roots() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!("http://{}/", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let mut connector = LazyHttpsConnector::new(
            HttpConnector::new(),
            Roots::Native,
            false,
            Duration::from_secs(10),
        );
        let connection =
            tokio::time::timeout(std::time::Duration::from_secs(1), connector.call(uri))
                .await
                .unwrap()
                .unwrap();
        assert!(matches!(connection, MaybeHttpsStream::Http(_)));
        assert!(NATIVE.0.lock().unwrap().is_none());
    }
    #[tokio::test]
    async fn unavailable_roots_fail_https_closed_but_allow_http() {
        const CHILD: &str = "ORRERY_TEST_UNAVAILABLE_ROOTS";
        if std::env::var_os(CHILD).is_none() {
            // Environment overrides belong only to the child: changing this
            // process's environment would race concurrent tests.
            let executable = std::env::current_exe().unwrap();
            let result = tokio::task::spawn_blocking(move || {
                std::process::Command::new(executable)
                    .args([
                        "--exact",
                        "tests::unavailable_roots_fail_https_closed_but_allow_http",
                        "--nocapture",
                    ])
                    .env(CHILD, "1")
                    .env("SSL_CERT_FILE", "/orrery-nonexistent-test-root.pem")
                    .env("SSL_CERT_DIR", "/orrery-nonexistent-test-roots")
                    .output()
                    .unwrap()
            })
            .await
            .unwrap();
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stdout)
            );
            return;
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mut tcp = HttpConnector::new();
        tcp.enforce_http(false);
        let mut connector =
            LazyHttpsConnector::new(tcp, Roots::Native, false, Duration::from_secs(10));
        for _ in 0..2 {
            let error = connector
                .call(format!("https://{address}/").parse().unwrap())
                .await
                .unwrap_err();
            assert!(error.to_string().contains("no native root CA certificates"));
            assert!(NATIVE.0.lock().unwrap().is_none());
        }
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(20), listener.accept())
                .await
                .is_err()
        );
        let connection = connector
            .call(format!("http://{address}/").parse().unwrap())
            .await
            .unwrap();
        assert!(matches!(connection, MaybeHttpsStream::Http(_)));
    }
}
