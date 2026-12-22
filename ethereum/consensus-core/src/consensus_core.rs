use std::cmp;
#[cfg(not(target_arch = "wasm32"))]
use std::time::{SystemTime, UNIX_EPOCH};

use alloy::primitives::B256;
use eyre::Result;
use ssz_types::BitVector;
use tracing::{info, warn};
use tree_hash::TreeHash;
#[cfg(target_arch = "wasm32")]
use wasmtimer::std::{SystemTime, UNIX_EPOCH};

use crate::consensus_spec::ConsensusSpec;
use crate::errors::ConsensusError;
use crate::proof::{
    is_current_committee_proof_valid, is_execution_block_hash_proof_valid,
    is_execution_payload_proof_valid, is_finality_proof_valid, is_finality_root_proof_valid,
    is_next_committee_proof_valid,
};
use crate::types::bls::Signature;
use crate::types::{
    BeaconBlockHeader, Bootstrap, FinalityUpdate, Forks, GenericUpdate, LightClientHeader,
    LightClientStore, OptimisticUpdate, Update,
};
use crate::utils::{
    calculate_fork_version, compute_committee_sign_root, compute_fork_data_root,
    get_participating_aggregate_pubkey,
};

pub fn verify_bootstrap<S: ConsensusSpec>(
    bootstrap: &Bootstrap<S>,
    checkpoint: B256,
    forks: &Forks,
) -> Result<()> {
    let header = bootstrap.header();
    if !is_valid_header::<S>(&header, forks) {
        return Err(ConsensusError::InvalidExecutionPayloadProof.into());
    }

    let committee_valid = is_current_committee_proof_valid(
        header.beacon(),
        bootstrap.current_sync_committee(),
        bootstrap.current_sync_committee_branch(),
        header.beacon().slot / S::slots_per_epoch(),
        forks,
    );

    let header_hash = header.beacon().tree_hash_root();
    let header_valid = header_hash == checkpoint;

    if !header_valid {
        return Err(ConsensusError::InvalidHeaderHash(header_hash, checkpoint).into());
    }

    if !committee_valid {
        return Err(ConsensusError::InvalidCurrentSyncCommitteeProof.into());
    }

    Ok(())
}

pub fn verify_update<S: ConsensusSpec>(
    update: &Update<S>,
    expected_current_slot: u64,
    store: &LightClientStore<S>,
    genesis_root: B256,
    forks: &Forks,
) -> Result<()> {
    let update = GenericUpdate::from(update);
    verify_generic_update::<S>(&update, expected_current_slot, store, genesis_root, forks)
}

pub fn verify_finality_update<S: ConsensusSpec>(
    update: &FinalityUpdate<S>,
    expected_current_slot: u64,
    store: &LightClientStore<S>,
    genesis_root: B256,
    forks: &Forks,
) -> Result<()> {
    let update = GenericUpdate::from(update);
    verify_generic_update::<S>(&update, expected_current_slot, store, genesis_root, forks)
}

pub fn verify_optimistic_update<S: ConsensusSpec>(
    update: &OptimisticUpdate<S>,
    expected_current_slot: u64,
    store: &LightClientStore<S>,
    genesis_root: B256,
    forks: &Forks,
) -> Result<()> {
    let update = GenericUpdate::from(update);
    verify_generic_update::<S>(&update, expected_current_slot, store, genesis_root, forks)
}

pub fn apply_bootstrap<S: ConsensusSpec>(
    store: &mut LightClientStore<S>,
    bootstrap: &Bootstrap<S>,
) {
    let header = bootstrap.header();
    *store = LightClientStore {
        finalized_header: header.clone(),
        current_sync_committee: bootstrap.current_sync_committee().clone(),
        next_sync_committee: None,
        optimistic_header: header.clone(),
        previous_max_active_participants: 0,
        current_max_active_participants: 0,
        best_valid_update: None,
    };
}

pub fn apply_update<S: ConsensusSpec>(
    store: &mut LightClientStore<S>,
    update: &Update<S>,
) -> Option<B256> {
    let update = GenericUpdate::from(update);
    apply_generic_update::<S>(store, &update)
}

pub fn apply_finality_update<S: ConsensusSpec>(
    store: &mut LightClientStore<S>,
    update: &FinalityUpdate<S>,
) -> Option<B256> {
    let update = GenericUpdate::from(update);
    apply_generic_update::<S>(store, &update)
}

pub fn apply_optimistic_update<S: ConsensusSpec>(
    store: &mut LightClientStore<S>,
    update: &OptimisticUpdate<S>,
) -> Option<B256> {
    let update = GenericUpdate::from(update);
    apply_generic_update::<S>(store, &update)
}

// implements state changes from apply_light_client_update and process_light_client_update in
// the specification
/// Returns the new checkpoint if one is created, otherwise None
pub fn apply_generic_update<S: ConsensusSpec>(
    store: &mut LightClientStore<S>,
    update: &GenericUpdate<S>,
) -> Option<B256> {
    let committee_bits = get_bits::<S>(&update.sync_aggregate.sync_committee_bits);

    // update best valid update
    if store.best_valid_update.is_none()
        || is_better_update(update, store.best_valid_update.as_ref().unwrap())
    {
        store.best_valid_update = Some(update.clone());
    }

    store.current_max_active_participants =
        u64::max(store.current_max_active_participants, committee_bits);

    let should_update_optimistic = committee_bits > safety_threshold(store)
        && update.attested_header.beacon().slot > store.optimistic_header.beacon().slot;

    if should_update_optimistic {
        store.optimistic_header = update.attested_header.clone();
    }

    let update_attested_period = calc_sync_period::<S>(update.attested_header.beacon().slot);

    let update_finalized_slot = update
        .finalized_header
        .as_ref()
        .map(|h| h.beacon().slot)
        .unwrap_or(0);

    let update_finalized_period = calc_sync_period::<S>(update_finalized_slot);

    let update_has_finalized_next_committee = store.next_sync_committee.is_none()
        && has_sync_update(update)
        && has_finality_update(update)
        && update_finalized_period == update_attested_period;

    let should_apply_update = {
        let has_majority = committee_bits * 3 >= S::sync_committee_size() * 2;
        if !has_majority {
            warn!("skipping block with low vote count");
        }

        let update_is_newer = update_finalized_slot > store.finalized_header.beacon().slot;
        let good_update = update_is_newer || update_has_finalized_next_committee;

        has_majority && good_update
    };

    if should_apply_update {
        let checkpoint = apply_update_no_quorum_check(store, update);
        store.best_valid_update = None;
        checkpoint
    } else {
        None
    }
}

fn apply_update_no_quorum_check<S: ConsensusSpec>(
    store: &mut LightClientStore<S>,
    update: &GenericUpdate<S>,
) -> Option<B256> {
    let store_period = calc_sync_period::<S>(store.finalized_header.beacon().slot);
    let update_finalized_slot = update
        .finalized_header
        .as_ref()
        .map(|h| h.beacon().slot)
        .unwrap_or(0);
    let update_finalized_period = calc_sync_period::<S>(update_finalized_slot);

    if store.next_sync_committee.is_none() {
        if update_finalized_period != store_period {
            return None;
        }
        store
            .next_sync_committee
            .clone_from(&update.next_sync_committee);
    } else if update_finalized_period == store_period + 1 {
        info!(target: "helios::consensus", "sync committee updated");
        store.current_sync_committee = store.next_sync_committee.clone().unwrap();
        store
            .next_sync_committee
            .clone_from(&update.next_sync_committee);
        store.previous_max_active_participants = store.current_max_active_participants;
        store.current_max_active_participants = 0;
    }

    if update_finalized_slot > store.finalized_header.beacon().slot {
        store.finalized_header = update.finalized_header.clone().unwrap();

        if store.finalized_header.beacon().slot > store.optimistic_header.beacon().slot {
            store.optimistic_header = store.finalized_header.clone();
        }

        if store
            .finalized_header
            .beacon()
            .slot
            .is_multiple_of(S::slots_per_epoch())
        {
            let checkpoint = store.finalized_header.beacon().tree_hash_root();
            return Some(checkpoint);
        }
    }

    None
}

// implements checks from validate_light_client_update and process_light_client_update in the
// specification
pub fn verify_generic_update<S: ConsensusSpec>(
    update: &GenericUpdate<S>,
    expected_current_slot: u64,
    store: &LightClientStore<S>,
    genesis_root: B256,
    forks: &Forks,
) -> Result<()> {
    let bits = get_bits::<S>(&update.sync_aggregate.sync_committee_bits);
    if bits == 0 {
        return Err(ConsensusError::InsufficientParticipation.into());
    }

    if !is_valid_header::<S>(&update.attested_header, forks) {
        return Err(ConsensusError::InvalidExecutionPayloadProof.into());
    }

    let update_finalized_slot = update
        .finalized_header
        .clone()
        .map(|v| v.beacon().slot)
        .unwrap_or_default();

    let valid_time: bool = expected_current_slot >= update.signature_slot
        && update.signature_slot > update.attested_header.beacon().slot
        && update.attested_header.beacon().slot >= update_finalized_slot;

    if !valid_time {
        return Err(ConsensusError::InvalidTimestamp.into());
    }

    let store_period = calc_sync_period::<S>(store.finalized_header.beacon().slot);
    let update_sig_period = calc_sync_period::<S>(update.signature_slot);
    let valid_period = if store.next_sync_committee.is_some() {
        update_sig_period == store_period || update_sig_period == store_period + 1
    } else {
        update_sig_period == store_period
    };
    if !valid_period {
        return Err(ConsensusError::InvalidPeriod.into());
    }

    let update_attested_period = calc_sync_period::<S>(update.attested_header.beacon().slot);
    let update_has_next_committee = store.next_sync_committee.is_none()
        && update.next_sync_committee.is_some()
        && update_attested_period == store_period;

    if update.attested_header.beacon().slot <= store.finalized_header.beacon().slot
        && !update_has_next_committee
    {
        return Err(ConsensusError::NotRelevant.into());
    }

    let update_attested_epoch = update.attested_header.beacon().slot / S::slots_per_epoch();

    if let Some(finalized_header) = &update.finalized_header {
        if let Some(finality_branch) = &update.finality_branch {
            if !is_valid_header::<S>(finalized_header, forks) {
                return Err(ConsensusError::InvalidExecutionPayloadProof.into());
            }

            let is_valid = is_finality_proof_valid(
                update.attested_header.beacon(),
                finalized_header.beacon(),
                finality_branch,
                update_attested_epoch,
                forks,
            );

            if !is_valid {
                return Err(ConsensusError::InvalidFinalityProof.into());
            }
        } else {
            return Err(ConsensusError::InvalidFinalityProof.into());
        }
    } else if let Some(finality_branch) = &update.finality_branch {
        // A missing finalized header means the genesis checkpoint, whose root is zero.
        let is_valid = is_finality_root_proof_valid(
            update.attested_header.beacon(),
            B256::ZERO,
            finality_branch,
            update_attested_epoch,
            forks,
        );

        if !is_valid {
            return Err(ConsensusError::InvalidFinalityProof.into());
        }
    }

    if update.next_sync_committee.is_some() != update.next_sync_committee_branch.is_some() {
        return Err(ConsensusError::InvalidNextSyncCommitteeProof.into());
    }
    if let Some(next_sync_committee) = &update.next_sync_committee {
        if update_attested_period == store_period
            && store
                .next_sync_committee
                .as_ref()
                .is_some_and(|known| known != next_sync_committee)
        {
            return Err(ConsensusError::InvalidNextSyncCommitteeProof.into());
        }
        if let Some(next_sync_committee_branch) = &update.next_sync_committee_branch {
            let is_valid = is_next_committee_proof_valid(
                update.attested_header.beacon(),
                next_sync_committee,
                next_sync_committee_branch,
                update_attested_epoch,
                forks,
            );

            if !is_valid {
                return Err(ConsensusError::InvalidNextSyncCommitteeProof.into());
            }
        } else {
            return Err(ConsensusError::InvalidNextSyncCommitteeProof.into());
        }
    }

    let sync_committee = if update_sig_period == store_period {
        &store.current_sync_committee
    } else {
        store.next_sync_committee.as_ref().unwrap()
    };

    let agg_pk = get_participating_aggregate_pubkey(
        sync_committee,
        &update.sync_aggregate.sync_committee_bits,
    )?;

    let fork_version = calculate_fork_version::<S>(forks, update.signature_slot.saturating_sub(1));
    let fork_data_root = compute_fork_data_root(fork_version, genesis_root);
    let is_valid_sig = verify_sync_committee_signature(
        &agg_pk,
        update.attested_header.beacon(),
        &update.sync_aggregate.sync_committee_signature,
        fork_data_root,
    );

    if !is_valid_sig {
        return Err(ConsensusError::InvalidSignature.into());
    }

    Ok(())
}

/// WARNING: `force_update` allows Helios to accept a header with less than a quorum of signatures.
/// Use with caution only in cases where it is not possible that valid updates are being censored.
pub fn force_update<S: ConsensusSpec>(store: &mut LightClientStore<S>, current_slot: u64) {
    if current_slot > store.finalized_header.beacon().slot + S::slots_per_sync_committee_period() {
        if let Some(mut best_valid_update) = store.best_valid_update.clone() {
            if best_valid_update
                .finalized_header
                .as_ref()
                .map(|header| header.beacon().slot)
                .unwrap_or_default()
                <= store.finalized_header.beacon().slot
            {
                best_valid_update.finalized_header =
                    Some(best_valid_update.attested_header.clone());
            }
            apply_update_no_quorum_check(store, &best_valid_update);
            store.best_valid_update = None;
        }
    }
}

pub fn expected_current_slot(now: SystemTime, genesis_time: u64) -> u64 {
    let now = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();

    let since_genesis = now - genesis_time;

    since_genesis / 12
}

pub fn calc_sync_period<S: ConsensusSpec>(slot: u64) -> u64 {
    let epoch = slot / S::slots_per_epoch();
    epoch / S::epochs_per_sync_committee_period()
}

pub fn get_bits<S: ConsensusSpec>(bitfield: &BitVector<S::SyncCommitteeSize>) -> u64 {
    bitfield.iter().filter(|v| *v).count() as u64
}

fn is_better_update<S: ConsensusSpec>(
    new_update: &GenericUpdate<S>,
    old_update: &GenericUpdate<S>,
) -> bool {
    let max_active_participants = new_update.sync_aggregate.sync_committee_bits.len() as u64;
    let new_num_active_participants = get_bits::<S>(&new_update.sync_aggregate.sync_committee_bits);
    let old_num_active_participants = get_bits::<S>(&old_update.sync_aggregate.sync_committee_bits);
    let new_has_supermajority = new_num_active_participants * 3 >= max_active_participants * 2;
    let old_has_supermajority = old_num_active_participants * 3 >= max_active_participants * 2;

    if new_has_supermajority != old_has_supermajority {
        return new_has_supermajority;
    }

    if !new_has_supermajority && new_num_active_participants != old_num_active_participants {
        return new_num_active_participants > old_num_active_participants;
    }

    // compare presence of relevant sync committee
    let new_has_relevant_sync_committee = new_update.next_sync_committee_branch.is_some()
        && calc_sync_period::<S>(new_update.attested_header.beacon().slot)
            == calc_sync_period::<S>(new_update.signature_slot);
    let old_has_relevant_sync_committee = old_update.next_sync_committee_branch.is_some()
        && calc_sync_period::<S>(old_update.attested_header.beacon().slot)
            == calc_sync_period::<S>(old_update.signature_slot);
    if new_has_relevant_sync_committee != old_has_relevant_sync_committee {
        return new_has_relevant_sync_committee;
    }

    // compare indication of any finality
    let new_has_finality = new_update.finality_branch.is_some();
    let old_has_finality = old_update.finality_branch.is_some();
    if new_has_finality != old_has_finality {
        return new_has_finality;
    }

    // compare sync committee finality
    if new_has_finality {
        let new_has_sync_committee_finality =
            calc_sync_period::<S>(
                new_update
                    .finalized_header
                    .clone()
                    .unwrap_or_default()
                    .beacon()
                    .slot,
            ) == calc_sync_period::<S>(new_update.attested_header.beacon().slot);
        let old_has_sync_committee_finality =
            calc_sync_period::<S>(
                old_update
                    .finalized_header
                    .clone()
                    .unwrap_or_default()
                    .beacon()
                    .slot,
            ) == calc_sync_period::<S>(old_update.attested_header.beacon().slot);
        if new_has_sync_committee_finality != old_has_sync_committee_finality {
            return new_has_sync_committee_finality;
        }
    }

    // tiebreaker 1: Sync committee participation beyond supermajority
    if new_num_active_participants != old_num_active_participants {
        return new_num_active_participants > old_num_active_participants;
    }

    // tiebreaker 2: Prefer older data (fewer changes to best)
    if new_update.attested_header.beacon().slot != old_update.attested_header.beacon().slot {
        return new_update.attested_header.beacon().slot < old_update.attested_header.beacon().slot;
    }

    // tiebreaker 3: prefer updates with earlier signature slots
    new_update.signature_slot < old_update.signature_slot
}

fn has_sync_update<S: ConsensusSpec>(update: &GenericUpdate<S>) -> bool {
    update.next_sync_committee.is_some() && update.next_sync_committee_branch.is_some()
}

fn has_finality_update<S: ConsensusSpec>(update: &GenericUpdate<S>) -> bool {
    update.finality_branch.is_some()
}

fn verify_sync_committee_signature(
    aggregate_public_key: &bls12_381::G1Affine,
    attested_header: &BeaconBlockHeader,
    signature: &Signature,
    fork_data_root: B256,
) -> bool {
    let header_root = attested_header.tree_hash_root();
    let signing_root = compute_committee_sign_root(header_root, fork_data_root);
    signature.verify(signing_root.as_slice(), aggregate_public_key)
}

fn safety_threshold<S: ConsensusSpec>(store: &LightClientStore<S>) -> u64 {
    cmp::max(
        store.current_max_active_participants,
        store.previous_max_active_participants,
    ) / 2
}

fn is_valid_header<S: ConsensusSpec>(header: &LightClientHeader, forks: &Forks) -> bool {
    let epoch = header.beacon().slot / S::slots_per_epoch();

    // This deviates from the spec in that it dos not check that the blob fields are unset prior to
    // deneb. This is fine since an honest sync committee will never sign an invalid block, which
    // includes blocks that have the blob fields set pre-deneb.
    if let LightClientHeader::Gloas(header) = header {
        is_execution_block_hash_proof_valid(
            &header.beacon,
            header.execution_block_hash,
            &header.execution_branch,
            epoch,
            forks,
        )
    } else if epoch >= forks.gloas.epoch {
        false
    } else if epoch < forks.capella.epoch {
        header.execution().is_err() && header.execution_branch().is_err()
    } else if let (Ok(execution), Ok(execution_branch)) =
        (header.execution(), header.execution_branch())
    {
        is_execution_payload_proof_valid(header.beacon(), execution, execution_branch)
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        consensus_spec::MinimalConsensusSpec,
        types::{
            bls::{PublicKey, Signature},
            Fork, LightClientHeaderBellatrix, SyncAggregate, SyncCommittee, UpdateBase,
        },
        utils::{calculate_fork_version, compute_committee_sign_root, compute_fork_data_root},
    };
    use bls12_381::{
        hash_to_curve::{ExpandMsgXmd, HashToCurve},
        G1Affine, G1Projective, G2Affine, G2Projective, Scalar,
    };
    use sha2::{Digest, Sha256};
    use ssz::Decode;
    use ssz_types::{BitVector, FixedVector};

    #[test]
    fn rejects_committee_branch_without_committee() {
        let mut update = GenericUpdate::<MinimalConsensusSpec> {
            attested_header: LightClientHeader::Bellatrix(LightClientHeaderBellatrix {
                beacon: BeaconBlockHeader {
                    slot: 1,
                    ..Default::default()
                },
            }),
            signature_slot: 2,
            next_sync_committee_branch: Some(vec![B256::ZERO; 5]),
            ..Default::default()
        };
        update
            .sync_aggregate
            .sync_committee_bits
            .set(0, true)
            .unwrap();
        let forks = Forks {
            capella: crate::types::Fork {
                epoch: u64::MAX,
                ..Default::default()
            },
            ..Default::default()
        };
        let err =
            verify_generic_update(&update, 2, &LightClientStore::default(), B256::ZERO, &forks)
                .unwrap_err();
        assert!(matches!(
            err.downcast_ref::<ConsensusError>(),
            Some(ConsensusError::InvalidNextSyncCommitteeProof)
        ));
    }

    #[test]
    #[ignore = "set CONSENSUS_SPEC_TESTS to the extracted tests directory"]
    fn official_update_ranking() {
        use ssz::Decode;
        use std::path::PathBuf;

        let root =
            PathBuf::from(std::env::var("CONSENSUS_SPEC_TESTS").expect("CONSENSUS_SPEC_TESTS"));
        for fork in ["capella", "deneb", "electra", "fulu", "gloas"] {
            let case = root
                .join("minimal")
                .join(fork)
                .join("light_client/update_ranking/pyspec_tests/update_ranking");
            let meta: serde_yaml::Value =
                serde_yaml::from_str(&std::fs::read_to_string(case.join("meta.yaml")).unwrap())
                    .unwrap();
            let count = meta["updates_count"].as_u64().unwrap();
            assert!(count > 0);
            let updates: Vec<GenericUpdate<MinimalConsensusSpec>> = (0..count)
                .map(|index| {
                    let compressed =
                        std::fs::read(case.join(format!("updates_{index}.ssz_snappy"))).unwrap();
                    let bytes = snap::raw::Decoder::new()
                        .decompress_vec(&compressed)
                        .unwrap();
                    GenericUpdate::from(&Update::from_ssz_bytes(&bytes).unwrap())
                })
                .collect();
            for (i, update) in updates.iter().enumerate() {
                for (j, other) in updates.iter().enumerate() {
                    assert_eq!(is_better_update(update, other), i < j, "{fork}: {i}, {j}");
                }
            }
        }
    }

    #[test]
    fn force_update_without_finality_uses_attested_header() {
        let mut store = LightClientStore::<MinimalConsensusSpec> {
            best_valid_update: Some(GenericUpdate {
                attested_header: LightClientHeader::Bellatrix(LightClientHeaderBellatrix {
                    beacon: BeaconBlockHeader {
                        slot: 1,
                        ..Default::default()
                    },
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        force_update(
            &mut store,
            MinimalConsensusSpec::slots_per_sync_committee_period() + 1,
        );
        assert_eq!(store.finalized_header.beacon().slot, 1);
        assert_eq!(store.optimistic_header.beacon().slot, 1);
        assert!(store.best_valid_update.is_none());
    }

    const COMMITTEE_SIZE: usize = 32;
    const GENESIS_ROOT: B256 = B256::ZERO;
    const GARBAGE_FINALITY_BRANCH: [B256; 6] = [B256::repeat_byte(0x77); 6];
    const CURRENT_SLOT: u64 = 2;

    fn inactive_fork() -> Fork {
        Fork {
            epoch: u64::MAX,
            ..Default::default()
        }
    }

    /// Bellatrix-layout headers and a depth-6 finality branch.
    fn pre_capella_forks() -> Forks {
        Forks {
            capella: inactive_fork(),
            deneb: inactive_fork(),
            electra: inactive_fork(),
            fulu: inactive_fork(),
            gloas: inactive_fork(),
            ..Default::default()
        }
    }

    fn secret(index: usize) -> Scalar {
        Scalar::from(index as u64 + 1)
    }

    fn committee() -> SyncCommittee<MinimalConsensusSpec> {
        let mut keys = Vec::with_capacity(COMMITTEE_SIZE);
        let mut aggregate = G1Projective::identity();
        for index in 0..COMMITTEE_SIZE {
            let point = G1Affine::from(G1Affine::generator() * secret(index));
            aggregate += G1Projective::from(point);
            keys.push(PublicKey::from_ssz_bytes(&point.to_compressed()).unwrap());
        }

        SyncCommittee {
            pubkeys: FixedVector::new(keys).unwrap(),
            aggregate_pubkey: PublicKey::from_ssz_bytes(&G1Affine::from(aggregate).to_compressed())
                .unwrap(),
        }
    }

    fn signed_store() -> LightClientStore<MinimalConsensusSpec> {
        LightClientStore {
            current_sync_committee: committee(),
            ..Default::default()
        }
    }

    fn bellatrix_header(slot: u64, state_root: B256) -> LightClientHeader {
        LightClientHeader::Bellatrix(LightClientHeaderBellatrix {
            beacon: BeaconBlockHeader {
                slot,
                state_root,
                ..Default::default()
            },
        })
    }

    fn sign_attested_header(
        attested: &BeaconBlockHeader,
        signature_slot: u64,
        forks: &Forks,
    ) -> Signature {
        let fork_version =
            calculate_fork_version::<MinimalConsensusSpec>(forks, signature_slot.saturating_sub(1));
        let fork_data_root = compute_fork_data_root(fork_version, GENESIS_ROOT);
        let signing_root = compute_committee_sign_root(attested.tree_hash_root(), fork_data_root);

        const DST: &[u8] = b"BLS_SIG_BLS12381G2_XMD:SHA-256_SSWU_RO_POP_";
        let hash = <G2Projective as HashToCurve<ExpandMsgXmd<Sha256>>>::hash_to_curve(
            signing_root.as_slice(),
            DST,
        );
        let secret_key = (0..COMMITTEE_SIZE).fold(Scalar::zero(), |acc, index| acc + secret(index));
        Signature::from_ssz_bytes(&G2Affine::from(hash * secret_key).to_compressed()).unwrap()
    }

    fn signed_update(
        finalized_header: LightClientHeader,
        finality_branch: [B256; 6],
        attested_state_root: B256,
    ) -> Update<MinimalConsensusSpec> {
        let forks = pre_capella_forks();
        let attested_header = bellatrix_header(1, attested_state_root);
        let mut bits = BitVector::new();
        for index in 0..COMMITTEE_SIZE {
            bits.set(index, true).unwrap();
        }

        Update::Base(UpdateBase {
            attested_header: attested_header.clone(),
            next_sync_committee: Default::default(),
            next_sync_committee_branch: Default::default(),
            finalized_header,
            finality_branch: FixedVector::new(finality_branch.to_vec()).unwrap(),
            sync_aggregate: SyncAggregate {
                sync_committee_bits: bits,
                sync_committee_signature: sign_attested_header(
                    attested_header.beacon(),
                    CURRENT_SLOT,
                    &forks,
                ),
            },
            signature_slot: CURRENT_SLOT,
        })
    }

    fn compute_merkle_root(leaf_root: B256, branch: &[B256], index: usize) -> B256 {
        let mut derived_root = leaf_root;
        let mut hasher = Sha256::new();

        for (i, node) in branch.iter().enumerate() {
            if !(index / 2usize.pow(i as u32)).is_multiple_of(2) {
                hasher.update(node);
                hasher.update(derived_root);
            } else {
                hasher.update(derived_root);
                hasher.update(node);
            }

            derived_root = B256::from_slice(hasher.finalize_reset().as_slice());
        }

        derived_root
    }

    fn assert_invalid_finality_proof(result: Result<()>) {
        let err = result.expect_err("expected InvalidFinalityProof");
        assert!(
            matches!(
                err.downcast_ref::<ConsensusError>(),
                Some(ConsensusError::InvalidFinalityProof)
            ),
            "{err:?}"
        );
    }

    #[test]
    fn empty_finalized_header_with_nonzero_finality_branch_is_rejected() {
        let update = signed_update(
            LightClientHeader::default(),
            GARBAGE_FINALITY_BRANCH,
            B256::repeat_byte(0x11),
        );
        assert_invalid_finality_proof(verify_update(
            &update,
            CURRENT_SLOT,
            &signed_store(),
            GENESIS_ROOT,
            &pre_capella_forks(),
        ));
    }

    #[test]
    fn slot_zero_finalized_header_with_nonzero_fields_and_branch_is_rejected() {
        let mut finalized_header = bellatrix_header(0, B256::repeat_byte(0x99));
        if let LightClientHeader::Bellatrix(header) = &mut finalized_header {
            header.beacon.proposer_index = 9;
            header.beacon.body_root = B256::repeat_byte(0x99);
        }

        let update = signed_update(
            finalized_header,
            GARBAGE_FINALITY_BRANCH,
            B256::repeat_byte(0x11),
        );
        assert_invalid_finality_proof(verify_update(
            &update,
            CURRENT_SLOT,
            &signed_store(),
            GENESIS_ROOT,
            &pre_capella_forks(),
        ));
    }

    #[test]
    fn empty_finalized_header_with_zero_root_finality_proof_is_accepted() {
        // Pre-Electra finalized_root is generalized index 41 at depth 6.
        let branch = [B256::repeat_byte(0x22); 6];
        let state_root = compute_merkle_root(B256::ZERO, &branch, 41);
        let update = signed_update(LightClientHeader::default(), branch, state_root);

        verify_update(
            &update,
            CURRENT_SLOT,
            &signed_store(),
            GENESIS_ROOT,
            &pre_capella_forks(),
        )
        .unwrap();
    }

    #[test]
    fn empty_finalized_header_with_zero_finality_branch_is_accepted() {
        let update = signed_update(
            LightClientHeader::default(),
            [B256::ZERO; 6],
            B256::repeat_byte(0x11),
        );

        verify_update(
            &update,
            CURRENT_SLOT,
            &signed_store(),
            GENESIS_ROOT,
            &pre_capella_forks(),
        )
        .unwrap();
    }
}
