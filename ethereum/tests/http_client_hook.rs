//! The consensus RPC client should be built through `helios_common::http`, so that a client
//! builder installed by the application (for example one with a PQ TLS policy) is honoured.

use helios_consensus_core::consensus_spec::MainnetConsensusSpec;
use helios_ethereum::rpc::{http_rpc::HttpRpc, ConsensusRpc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::oneshot,
};

#[tokio::test]
async fn http_rpc_uses_installed_client_builder() {
    helios_common::http::set_client_builder(|| {
        reqwest::Client::builder().user_agent("helios-consensus-hook-test")
    })
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut buf = vec![0; 4096];
        let n = s.read(&mut buf).await.unwrap();
        tx.send(String::from_utf8_lossy(&buf[..n]).to_lowercase())
            .unwrap();
        let _ = s
            .write_all(b"HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
            .await;
    });

    let rpc = <HttpRpc as ConsensusRpc<MainnetConsensusSpec>>::new(&format!("http://{addr}"));
    // The response is an error; all we care about is how the request was made.
    let _ = ConsensusRpc::<MainnetConsensusSpec>::get_finality_update(&rpc).await;
    let request = rx.await.unwrap();
    assert!(
        request.contains("user-agent: helios-consensus-hook-test"),
        "{request}"
    );
}
