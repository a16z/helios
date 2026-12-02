use std::time::Duration;

use alloy::eips::BlockId;
use helios_common::execution_provider::{AccountProvider, BlockProvider};
use helios_core::execution::providers::{
    block::block_cache::BlockCache, rpc::RpcExecutionProvider,
};
use helios_ethereum::spec::Ethereum;
use helios_test_utils::{rpc_block, rpc_proof};
use tokio::{io::AsyncReadExt, net::TcpListener, sync::oneshot};

#[tokio::test]
async fn stalled_request_fails_instead_of_hanging() {
    // Accepts the connection, reads the request, and never replies.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (received_tx, received_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let read = socket.read(&mut [0; 1024]).await.unwrap();
        assert!(read > 0);
        received_tx.send(()).unwrap();
        std::future::pending::<()>().await;
        drop(socket);
    });

    let cache = BlockCache::<Ethereum>::new();
    cache.push_block(rpc_block(), BlockId::latest()).await;
    let provider = RpcExecutionProvider::<Ethereum, _, ()>::new(
        url.parse().unwrap(),
        cache,
        Default::default(),
    );
    let mut request = tokio::spawn(async move {
        provider
            .get_account(rpc_proof().address, &[], false, BlockId::latest())
            .await
    });

    // Once the request is waiting on the reply, pausing the clock lets the request timeout
    // elapse without waiting for it in real time.
    tokio::select! {
        received = received_rx => received.unwrap(),
        result = &mut request => panic!("request ended before reaching the server: {result:?}"),
    }
    tokio::time::pause();
    let result = tokio::time::timeout(Duration::from_secs(300), request).await;
    server.abort();

    let result = result.expect("request still pending after 300 s").unwrap();
    assert!(result.is_err(), "{result:?}");
}
