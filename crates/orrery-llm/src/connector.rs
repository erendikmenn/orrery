//! The connector under the LLM client: resolves the host, checks every
//! address it resolves to against the [`EgressPolicy`], and connects to a
//! checked address (no second resolution, so a DNS answer cannot change
//! between the check and the connection). TLS (with the host name
//! verified) is layered on top by `hyper-rustls`; hyper's client never
//! follows redirects.

use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use hyper::Uri;
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;

use crate::policy::{EgressError, EgressPolicy};

/// Resolves host names to addresses.
pub trait Resolve: Send + Sync + std::fmt::Debug {
    /// The addresses of `host` (a name, never an address literal).
    fn resolve(
        &self,
        host: String,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<IpAddr>>> + Send>>;
}

/// The system resolver (`getaddrinfo`, on the blocking pool).
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemResolver;

impl Resolve for SystemResolver {
    fn resolve(
        &self,
        host: String,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<IpAddr>>> + Send>> {
        Box::pin(async move {
            Ok(tokio::net::lookup_host((host.as_str(), port))
                .await?
                .map(|addr| addr.ip())
                .collect())
        })
    }
}

/// Fixed answers, for tests: a name maps to its addresses.
#[derive(Clone, Debug, Default)]
pub struct StaticResolver(pub HashMap<String, Vec<IpAddr>>);

impl Resolve for StaticResolver {
    fn resolve(
        &self,
        host: String,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<IpAddr>>> + Send>> {
        let found = self.0.get(&host.to_ascii_lowercase()).cloned();
        Box::pin(async move {
            found.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::NotFound, "no such host"))
        })
    }
}

/// Why the connector did not connect.
#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    /// The policy refused the destination.
    #[error(transparent)]
    Egress(#[from] EgressError),
    /// No checked address accepted a connection in time.
    #[error("connecting to the provider failed")]
    Connect,
    /// The connection did not open in time.
    #[error("connecting to the provider timed out")]
    Timeout,
}

/// A hyper connector that enforces the egress policy.
#[derive(Clone, Debug)]
pub struct SafeConnector {
    policy: Arc<EgressPolicy>,
    resolver: Arc<dyn Resolve>,
    connect_timeout: Duration,
}

impl SafeConnector {
    /// A connector enforcing `policy`, resolving with `resolver`.
    pub fn new(
        policy: Arc<EgressPolicy>,
        resolver: Arc<dyn Resolve>,
        connect_timeout: Duration,
    ) -> Self {
        Self {
            policy,
            resolver,
            connect_timeout,
        }
    }
}

/// The addresses of `host`, each checked: an address literal as is, a
/// name resolved. Every address must pass, so an answer that mixes public
/// and private addresses is refused.
pub(crate) async fn checked_addresses(
    policy: &EgressPolicy,
    resolver: &dyn Resolve,
    host: &str,
    port: u16,
) -> Result<Vec<SocketAddr>, EgressError> {
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let addresses = match bare.parse::<IpAddr>() {
        Ok(addr) => vec![addr],
        Err(_) => resolver
            .resolve(bare.to_owned(), port)
            .await
            .map_err(|_| EgressError::Unresolved)?,
    };
    if addresses.is_empty() {
        return Err(EgressError::Unresolved);
    }
    if !addresses
        .iter()
        .all(|addr| policy.address_allowed(bare, *addr))
    {
        return Err(EgressError::DeniedAddress);
    }
    Ok(addresses
        .into_iter()
        .map(|addr| SocketAddr::new(addr, port))
        .collect())
}

impl tower_service::Service<Uri> for SafeConnector {
    type Response = TokioIo<TcpStream>;
    type Error = ConnectError;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, ConnectError>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, uri: Uri) -> Self::Future {
        let policy = Arc::clone(&self.policy);
        let resolver = Arc::clone(&self.resolver);
        let timeout = self.connect_timeout;
        Box::pin(async move {
            let host = uri.host().ok_or(EgressError::NotAUrl)?.to_owned();
            let port = uri.port_u16().unwrap_or(match uri.scheme_str() {
                Some("http") => 80,
                _ => 443,
            });
            let connect = async {
                let addresses = checked_addresses(&policy, resolver.as_ref(), &host, port).await?;
                let mut last = ConnectError::Connect;
                for addr in addresses {
                    match TcpStream::connect(addr).await {
                        Ok(stream) => {
                            let _ = stream.set_nodelay(true);
                            return Ok(TokioIo::new(stream));
                        }
                        Err(_) => last = ConnectError::Connect,
                    }
                }
                Err(last)
            };
            tokio::time::timeout(timeout, connect)
                .await
                .map_err(|_| ConnectError::Timeout)?
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolver(pairs: &[(&str, &str)]) -> StaticResolver {
        let mut map: HashMap<String, Vec<IpAddr>> = HashMap::new();
        for (host, addr) in pairs {
            map.entry((*host).to_owned())
                .or_default()
                .push(addr.parse().unwrap());
        }
        StaticResolver(map)
    }

    #[tokio::test]
    async fn every_resolved_address_is_checked() {
        let policy = EgressPolicy::new(&[], false).unwrap();
        let dns = resolver(&[
            ("api.example.com", "93.184.215.14"),
            ("metadata.example.com", "169.254.169.254"),
            ("rebind.example.com", "93.184.215.14"),
            ("rebind.example.com", "10.0.0.5"),
            ("v6.example.com", "fd00:ec2::254"),
        ]);
        assert_eq!(
            checked_addresses(&policy, &dns, "api.example.com", 443)
                .await
                .unwrap(),
            [SocketAddr::new("93.184.215.14".parse().unwrap(), 443)]
        );
        for host in [
            "metadata.example.com",
            "rebind.example.com",
            "v6.example.com",
            "127.0.0.1",
            "[::1]",
            "169.254.169.254",
        ] {
            assert_eq!(
                checked_addresses(&policy, &dns, host, 443).await.err(),
                Some(EgressError::DeniedAddress),
                "{host}"
            );
        }
        assert_eq!(
            checked_addresses(&policy, &dns, "unknown.example.com", 443)
                .await
                .err(),
            Some(EgressError::Unresolved)
        );
        // The allowlist admits a private host by name.
        let allowing = EgressPolicy::new(&["metadata.example.com".to_owned()], false).unwrap();
        assert!(
            checked_addresses(&allowing, &dns, "metadata.example.com", 443)
                .await
                .is_ok()
        );
    }

    /// Records the port of every lookup and answers with no address.
    #[derive(Debug, Default)]
    struct Ports(std::sync::Mutex<Vec<u16>>);

    impl Resolve for Ports {
        fn resolve(
            &self,
            _host: String,
            port: u16,
        ) -> Pin<Box<dyn Future<Output = std::io::Result<Vec<IpAddr>>> + Send>> {
            self.0.lock().unwrap().push(port);
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    #[tokio::test]
    async fn the_port_is_the_urls_own_or_its_schemes() {
        let ports = Arc::new(Ports::default());
        let mut connector = SafeConnector::new(
            Arc::new(EgressPolicy::default()),
            ports.clone(),
            Duration::from_secs(5),
        );
        for uri in [
            "http://provider.example/v1",
            "https://provider.example/v1",
            "http://provider.example:8080/v1",
            "https://provider.example:8443/v1",
        ] {
            let call = tower_service::Service::call(&mut connector, uri.parse().unwrap());
            assert!(
                matches!(
                    call.await.err(),
                    Some(ConnectError::Egress(EgressError::Unresolved))
                ),
                "{uri}"
            );
        }
        assert_eq!(*ports.0.lock().unwrap(), [80, 443, 8080, 8443]);
    }
}
