//! The HTTP client of the S3 backend.
//!
//! `object_store`'s built-in client is reqwest, whose rustls setup brings
//! in aws-lc-rs and a platform verifier with bundled root certificates
//! (CDLA-Permissive-2.0, outside the license policy of ADR 0009). This
//! connector is hyper with rustls on ring and the operating system's root
//! certificates, the same TLS stack as the Postgres driver. Retries,
//! signing and credentials stay with `object_store`; errors are classified
//! so that it retries connection failures and timeouts.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use http_body_util::BodyExt as _;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector as TcpConnector;
use hyper_util::rt::TokioExecutor;
use object_store::ClientOptions;
use object_store::client::{
    HttpClient, HttpConnector, HttpError, HttpErrorKind, HttpRequest, HttpRequestBody,
    HttpResponse, HttpResponseBody, HttpService,
};

/// How long to wait for a TCP (and TLS) connection.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait for a response's headers. Bodies stream without a
/// deadline, so large downloads are not cut off.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long an idle pooled connection is kept.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// Builds hyper clients for `object_store`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct HyperConnector;

impl HttpConnector for HyperConnector {
    fn connect(&self, _options: &ClientOptions) -> object_store::Result<HttpClient> {
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut tcp = TcpConnector::new();
        tcp.enforce_http(false);
        tcp.set_connect_timeout(Some(CONNECT_TIMEOUT));
        tcp.set_nodelay(true);
        let https = HttpsConnectorBuilder::new()
            .with_provider_and_native_roots(provider)
            .map_err(|source| object_store::Error::Generic {
                store: "S3",
                source: Box::new(source),
            })?
            .https_or_http()
            .enable_http1()
            .enable_http2()
            .wrap_connector(tcp);
        let client = Client::builder(TokioExecutor::new())
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .build(https);
        Ok(HttpClient::new(HyperService { client }))
    }
}

#[derive(Debug)]
struct HyperService {
    client: Client<HttpsConnector<TcpConnector>, HttpRequestBody>,
}

#[async_trait]
impl HttpService for HyperService {
    async fn call(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let response = tokio::time::timeout(RESPONSE_TIMEOUT, self.client.request(request))
            .await
            .map_err(|elapsed| HttpError::new(HttpErrorKind::Timeout, elapsed))?
            .map_err(|err| {
                let kind = if err.is_connect() {
                    HttpErrorKind::Connect
                } else {
                    request_error_kind(&err)
                };
                HttpError::new(kind, err)
            })?;
        let (parts, body) = response.into_parts();
        let body = body.map_err(|err| {
            let kind = request_error_kind(&err);
            HttpError::new(kind, err)
        });
        Ok(HttpResponse::from_parts(parts, HttpResponseBody::new(body)))
    }
}

/// Classifies a failure after the connection was made, as `object_store`
/// does for reqwest: dropped connections are retried.
fn request_error_kind(err: &(dyn std::error::Error + 'static)) -> HttpErrorKind {
    let mut source = Some(err);
    while let Some(err) = source {
        if let Some(err) = err.downcast_ref::<hyper::Error>() {
            if err.is_timeout() {
                return HttpErrorKind::Timeout;
            }
            if err.is_closed() || err.is_incomplete_message() || err.is_body_write_aborted() {
                return HttpErrorKind::Request;
            }
        }
        if let Some(err) = err.downcast_ref::<std::io::Error>() {
            match err.kind() {
                std::io::ErrorKind::TimedOut => return HttpErrorKind::Timeout,
                std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::UnexpectedEof => return HttpErrorKind::Interrupted,
                _ => {}
            }
        }
        source = err.source();
    }
    HttpErrorKind::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_failures_are_classified_for_retries() {
        let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
        assert_eq!(request_error_kind(&reset), HttpErrorKind::Interrupted);
        let timed_out = std::io::Error::from(std::io::ErrorKind::TimedOut);
        assert_eq!(request_error_kind(&timed_out), HttpErrorKind::Timeout);
        let other = std::io::Error::other("other");
        assert_eq!(request_error_kind(&other), HttpErrorKind::Unknown);
    }

    #[tokio::test]
    async fn connection_failures_are_connect_errors() {
        // Nothing listens on port 9 of the loopback address.
        let client = HyperConnector.connect(&ClientOptions::new()).unwrap();
        let request = http::Request::get("http://127.0.0.1:9/")
            .body(HttpRequestBody::empty())
            .unwrap();
        let err = client.execute(request).await.unwrap_err();
        assert_eq!(err.kind(), HttpErrorKind::Connect, "{err}");
    }
}
