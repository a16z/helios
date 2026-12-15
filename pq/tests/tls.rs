//! Handshakes against a local rustls server with a self-signed certificate.
#![cfg(feature = "tls")]

use std::sync::Arc;

use helios_pq::tls::{probe, reqwest_client_builder, PqTlsPolicy};
use rustls::{
    crypto::{aws_lc_rs, CryptoProvider, SupportedKxGroup},
    pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    RootCertStore, ServerConfig,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_rustls::TlsAcceptor;

/// Starts a server that accepts connections forever, offering only `groups`. Returns its URL and
/// a root store that trusts it.
async fn server(groups: Vec<&'static dyn SupportedKxGroup>) -> (String, RootCertStore) {
    let cert = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert_der = CertificateDer::from(cert.cert.der().to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(cert.key_pair.serialize_der()));

    let provider = CryptoProvider {
        kx_groups: groups,
        ..aws_lc_rs::default_provider()
    };
    let config = ServerConfig::builder_with_provider(Arc::new(provider))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert_der.clone()], key)
        .unwrap();
    let acceptor = TlsAcceptor::from(Arc::new(config));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                if let Ok(mut tls) = acceptor.accept(tcp).await {
                    // Read the request first; answering early confuses HTTP clients.
                    let mut buf = [0u8; 4096];
                    let _ = tls.read(&mut buf).await;
                    let _ = tls
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok",
                        )
                        .await;
                    let _ = tls.shutdown().await;
                }
            });
        }
    });

    let mut roots = RootCertStore::empty();
    roots.add(cert_der).unwrap();
    (format!("https://localhost:{port}/"), roots)
}

#[tokio::test]
async fn reports_hybrid_group_when_server_supports_it() {
    let (url, roots) = server(vec![
        aws_lc_rs::kx_group::X25519MLKEM768,
        aws_lc_rs::kx_group::X25519,
    ])
    .await;
    let info = probe(&url, PqTlsPolicy::Prefer, roots.clone())
        .await
        .unwrap();
    assert_eq!(info.kx_group, "X25519MLKEM768");
    assert_eq!(info.version, "TLSv1.3");
    assert!(info.post_quantum);

    assert!(
        probe(&url, PqTlsPolicy::Require, roots)
            .await
            .unwrap()
            .post_quantum
    );
}

#[tokio::test]
async fn classical_server_is_reported_and_fails_under_require() {
    let (url, roots) = server(vec![aws_lc_rs::kx_group::X25519]).await;
    let info = probe(&url, PqTlsPolicy::Prefer, roots.clone())
        .await
        .unwrap();
    assert_eq!(info.kx_group, "X25519");
    assert!(!info.post_quantum);

    assert!(probe(&url, PqTlsPolicy::Require, roots).await.is_err());
}

#[tokio::test]
async fn untrusted_certificate_fails() {
    let (url, _) = server(vec![aws_lc_rs::kx_group::X25519MLKEM768]).await;
    assert!(probe(&url, PqTlsPolicy::Prefer, RootCertStore::empty())
        .await
        .is_err());
}

#[tokio::test]
async fn rejects_non_https_urls() {
    let err = probe(
        "http://localhost/",
        PqTlsPolicy::Prefer,
        RootCertStore::empty(),
    )
    .await
    .unwrap_err();
    assert!(err.to_string().contains("expected https"));
}

async fn get(url: &str, policy: PqTlsPolicy, roots: RootCertStore) -> reqwest::Result<String> {
    let client = reqwest_client_builder(policy, roots).unwrap().build()?;
    client.get(url).send().await?.text().await
}

#[tokio::test]
async fn reqwest_client_talks_to_a_hybrid_server_under_require() {
    let (url, roots) = server(vec![aws_lc_rs::kx_group::X25519MLKEM768]).await;
    assert_eq!(get(&url, PqTlsPolicy::Require, roots).await.unwrap(), "ok");
}

#[tokio::test]
async fn reqwest_client_policy_decides_about_classical_servers() {
    let (url, roots) = server(vec![aws_lc_rs::kx_group::X25519]).await;
    assert_eq!(
        get(&url, PqTlsPolicy::Prefer, roots.clone()).await.unwrap(),
        "ok"
    );
    assert!(get(&url, PqTlsPolicy::Require, roots).await.is_err());
}

#[tokio::test]
async fn alloy_reqwest_client_follows_the_policy_too() {
    use helios_pq::tls::alloy_reqwest_client_builder;
    let get = |url: String, policy, roots| async move {
        let client = alloy_reqwest_client_builder(policy, roots)
            .unwrap()
            .build()
            .unwrap();
        client.get(url).send().await?.text().await
    };
    let (pq_url, pq_roots) = server(vec![aws_lc_rs::kx_group::X25519MLKEM768]).await;
    assert_eq!(
        get(pq_url, PqTlsPolicy::Require, pq_roots).await.unwrap(),
        "ok"
    );

    let (classic_url, classic_roots) = server(vec![aws_lc_rs::kx_group::X25519]).await;
    assert!(get(classic_url, PqTlsPolicy::Require, classic_roots)
        .await
        .is_err());
}
