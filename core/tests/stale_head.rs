#[path = "support/metadata.rs"]
mod metadata;

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use alloy::{
    eips::BlockId,
    primitives::B256,
    rpc::types::{Block, BlockTransactions, Filter},
};
use async_trait::async_trait;
use eyre::Result;
use helios_common::execution_provider::BlockProvider;
use helios_core::{
    client::{api::HeliosApi, node::Node},
    consensus::{Consensus, TrustedBlockRef},
    execution::providers::{block::block_cache::BlockCache, rpc::RpcExecutionProvider},
};
use helios_ethereum::spec::Ethereum;
use tokio::sync::{mpsc, watch};

struct TestConsensus {
    latest: Option<mpsc::Receiver<TrustedBlockRef<Block>>>,
    finalized: Option<watch::Receiver<Option<TrustedBlockRef<Block>>>>,
}

#[async_trait]
impl Consensus<Block> for TestConsensus {
    fn block_recv(&mut self) -> Option<mpsc::Receiver<TrustedBlockRef<Block>>> {
        self.latest.take()
    }
    fn finalized_block_recv(&mut self) -> Option<watch::Receiver<Option<TrustedBlockRef<Block>>>> {
        self.finalized.take()
    }
    fn checkpoint_recv(&self) -> Option<watch::Receiver<Option<B256>>> {
        None
    }
    fn expected_highest_block(&self) -> u64 {
        101
    }
    fn chain_id(&self) -> u64 {
        1
    }
    fn shutdown(&self) -> Result<()> {
        Ok(())
    }
    async fn wait_synced(&self) -> Result<()> {
        Ok(())
    }
}

/// The senders behind the node's latest and finalized head streams.
type Heads = (
    mpsc::Sender<TrustedBlockRef<Block>>,
    watch::Sender<Option<TrustedBlockRef<Block>>>,
);

type TestNode =
    Node<Ethereum, TestConsensus, RpcExecutionProvider<Ethereum, BlockCache<Ethereum>, ()>>;

/// A block at height 101 whose timestamp is `age` seconds in the past.
fn block_with_age(age: u64) -> Block {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let (mut block, _) = metadata::fixture(
        vec![metadata::envelopes(false)[0].clone()],
        now - age,
        11684671,
        0,
        true,
    );
    block.header.number = 101;
    block.header.hash = block.header.hash_slow();
    let BlockTransactions::Full(txs) = &mut block.transactions else {
        panic!()
    };
    for tx in txs {
        tx.block_hash = Some(block.header.hash);
        tx.block_number = Some(101);
    }
    block
}

/// Starts a node whose latest head is `block`. The execution RPC is unreachable, so any
/// request that gets past the head checks fails with a connection error.
async fn node_with_head(block: Block) -> (TestNode, Heads) {
    let (latest, latest_rx) = mpsc::channel(1);
    // Keep both senders alive: the node stops following heads once either stream closes.
    let (finalized, finalized_rx) = watch::channel(None);
    let consensus = TestConsensus {
        latest: Some(latest_rx),
        finalized: Some(finalized_rx),
    };
    let execution = RpcExecutionProvider::<Ethereum, _, ()>::new(
        "http://127.0.0.1:1".parse().unwrap(),
        BlockCache::<Ethereum>::new(),
        metadata::forks(),
    );
    let node = Node::new(consensus, execution, metadata::forks());
    latest.send(TrustedBlockRef::Full(block)).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while node
            .execution
            .get_block(BlockId::latest(), false)
            .await
            .unwrap()
            .is_none()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    (node, (latest, finalized))
}

fn assert_out_of_sync<T: std::fmt::Debug>(result: Result<T>) {
    let error = result.unwrap_err().to_string();
    assert!(error.contains("out of sync"), "{error}");
}

#[tokio::test]
async fn latest_reads_reject_a_stale_head() {
    let (node, _heads) = node_with_head(block_with_age(600)).await;

    assert_out_of_sync(node.get_block(BlockId::latest(), false).await);
    assert_out_of_sync(node.get_block_transaction_count(BlockId::latest()).await);
    assert_out_of_sync(node.get_blob_base_fee().await);
    assert_out_of_sync(node.get_logs(&Filter::new()).await);
    assert_out_of_sync(node.get_logs(&Filter::new().from_block(100)).await);

    // Reads pinned to a block number do not depend on the head's age.
    assert_eq!(
        node.get_block_transaction_count(101.into()).await.unwrap(),
        Some(1)
    );
}

#[tokio::test]
async fn latest_reads_accept_a_fresh_head() {
    let (node, _heads) = node_with_head(block_with_age(0)).await;

    assert_eq!(
        node.get_block_transaction_count(BlockId::latest())
            .await
            .unwrap(),
        Some(1)
    );
    assert!(node.get_blob_base_fee().await.is_ok());
}
