//! The hook is process-global, so it gets its own test binary.

use std::sync::atomic::{AtomicUsize, Ordering};

use helios_common::http::{
    alloy_client_builder, client_builder, has_custom_client_builder, reqwest_alloy,
    set_alloy_client_builder, set_client_builder,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};

static CALLS: AtomicUsize = AtomicUsize::new(0);
static ALLOY_CALLS: AtomicUsize = AtomicUsize::new(0);

/// Serves one request and responds with the request head as the body.
async fn echo_once() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut buf = vec![0; 4096];
        let n = s.read(&mut buf).await.unwrap();
        let req = String::from_utf8_lossy(&buf[..n]).to_string();
        let resp = format!(
            "HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{req}",
            req.len()
        );
        s.write_all(resp.as_bytes()).await.unwrap();
    });
    format!("http://{addr}/")
}

#[tokio::test]
async fn installed_builder_is_used_and_only_once() {
    set_client_builder(|| {
        CALLS.fetch_add(1, Ordering::SeqCst);
        reqwest::Client::builder().user_agent("helios-hook-test")
    })
    .unwrap();
    assert!(set_client_builder(reqwest::Client::builder).is_err());
    assert!(has_custom_client_builder());

    let body = client_builder()
        .build()
        .unwrap()
        .get(echo_once().await)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.to_lowercase().contains("user-agent: helios-hook-test"),
        "{body}"
    );
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn alloy_builder_has_its_own_hook() {
    set_alloy_client_builder(|| {
        ALLOY_CALLS.fetch_add(1, Ordering::SeqCst);
        reqwest_alloy::Client::builder().user_agent("helios-alloy-hook-test")
    })
    .unwrap();
    assert!(set_alloy_client_builder(reqwest_alloy::Client::builder).is_err());

    let body = alloy_client_builder()
        .build()
        .unwrap()
        .get(echo_once().await)
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        body.to_lowercase()
            .contains("user-agent: helios-alloy-hook-test"),
        "{body}"
    );
    assert_eq!(ALLOY_CALLS.load(Ordering::SeqCst), 1);
}
