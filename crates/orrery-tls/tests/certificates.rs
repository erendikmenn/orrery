//! Generated certificates exercise the real TLS verifier without storing keys.
#![allow(clippy::unwrap_used)]
use hyper_util::client::legacy::connect::HttpConnector;
use orrery_tls::{LazyHttpsConnector, Roots};
use rcgen::{
    BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, KeyUsagePurpose, date_time_ymd,
};
use rustls::{RootCertStore, ServerConfig, ServerConnection, pki_types::PrivatePkcs8KeyDer};
use std::{
    net::TcpListener,
    sync::Arc,
    time::{Duration, Instant},
};
use tower_service::Service as _;

fn certificates(hostname: &str, expired: bool, trusted: bool) -> (ServerConfig, RootCertStore) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let ca_cert = ca.self_signed(&ca_key).unwrap();
    let issuer = Issuer::from_params(&ca, &ca_key);
    let leaf_key = KeyPair::generate().unwrap();
    let mut leaf = CertificateParams::new(vec![hostname.to_owned()]).unwrap();
    if expired {
        leaf.not_before = date_time_ymd(2020, 1, 1);
        leaf.not_after = date_time_ymd(2021, 1, 1);
    }
    let leaf = leaf.signed_by(&leaf_key, &issuer).unwrap();
    let server =
        ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![leaf.der().clone(), ca_cert.der().clone()],
                PrivatePkcs8KeyDer::from(leaf_key.serialize_der()).into(),
            )
            .unwrap();
    let mut roots = RootCertStore::empty();
    if trusted {
        roots.add(ca_cert.der().clone()).unwrap();
    }
    (server, roots)
}

async fn handshake(hostname: &str, expired: bool, trusted: bool) -> Result<(), String> {
    let (server, roots) = certificates(hostname, expired, trusted);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let serving = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(error) => return Err(error),
            }
        };
        stream.set_nonblocking(false)?;
        stream.set_read_timeout(Some(Duration::from_secs(3)))?;
        stream.set_write_timeout(Some(Duration::from_secs(3)))?;
        let mut connection = ServerConnection::new(Arc::new(server)).unwrap();
        while connection.is_handshaking() {
            connection.complete_io(&mut stream)?;
        }
        Ok(())
    });
    let mut tcp = HttpConnector::new();
    tcp.enforce_http(false);
    let mut connector = LazyHttpsConnector::new(
        tcp,
        Roots::Custom(Arc::new(roots)),
        false,
        Duration::from_secs(2),
    );
    let connected = connector
        .call(format!("https://{address}/").parse().unwrap())
        .await;
    let result = connected.map(|_| ()).map_err(|error| format!("{error:?}"));
    let server_result = serving.await.unwrap();
    if result.is_ok() {
        assert!(server_result.is_ok());
    }
    result
}

#[tokio::test]
async fn certificate_verification_rejects_each_invalid_fixture() {
    // The positive control proves failures below come from verification,
    // rather than a broken listener or an unusable generated certificate.
    assert!(handshake("127.0.0.1", false, true).await.is_ok());
    for (hostname, expired, trusted, reason) in [
        ("127.0.0.1", false, false, "UnknownIssuer"),
        ("another.example", false, true, "NotValidForName"),
        ("127.0.0.1", true, true, "Expired"),
    ] {
        let error = handshake(hostname, expired, trusted).await.unwrap_err();
        assert!(error.contains(reason), "expected {reason}: {error}");
    }
}
