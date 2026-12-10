//! Cost of the post-quantum operations Helios does: deriving keys, signing, and verifying
//! signatures and signed checkpoints.
//!
//! `cargo bench -p helios-pq`. Note the workspace release profile (which benches inherit) uses
//! `opt-level = "z"`, so these are the numbers for the size-optimised binary Helios ships.

use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use helios_pq::{Algorithm, CheckpointStatement, DetachedSignature, SecretKey, SignedCheckpoint};

const CTX: &[u8] = b"helios-bench";
const MSG: &[u8] = &[0x42; 81]; // the size of a checkpoint statement for "mainnet"

fn primitives(c: &mut Criterion) {
    let mut g = c.benchmark_group("primitives");
    for alg in Algorithm::ALL {
        if alg == Algorithm::SlhDsaSha2_128s {
            // Signing takes long enough that the default sample count would take minutes.
            g.sample_size(10);
        }
        let sk = SecretKey::from_seed(alg, [7; 32]);
        let pk = sk.public_key();
        let sig = sk.sign(CTX, MSG).unwrap();
        g.bench_function(BenchmarkId::new("public_key", alg), |b| {
            b.iter(|| sk.public_key())
        });
        g.bench_function(BenchmarkId::new("sign", alg), |b| {
            b.iter(|| sk.sign(CTX, MSG).unwrap())
        });
        g.bench_function(BenchmarkId::new("verify", alg), |b| {
            b.iter(|| pk.verify(CTX, MSG, &sig).unwrap())
        });
    }
    g.finish();
}

fn checkpoints(c: &mut Criterion) {
    let keys: Vec<_> = (1..=3u8)
        .map(|i| SecretKey::from_seed(Algorithm::MlDsa65, [i; 32]))
        .collect();
    let trusted: Vec<_> = keys.iter().map(|k| k.public_key()).collect();
    let signed = SignedCheckpoint::sign(
        CheckpointStatement::new("mainnet", [0x11; 32], 1_700_000_000),
        &keys.iter().collect::<Vec<_>>(),
    )
    .unwrap();
    let json = signed.to_json();

    c.bench_function("checkpoint/parse_and_verify_2_of_3_mldsa65", |b| {
        b.iter(|| {
            SignedCheckpoint::from_json(&json)
                .unwrap()
                .verify_threshold("mainnet", &trusted, 2)
                .unwrap()
        })
    });

    let config = vec![b'x'; 4096];
    let sig = DetachedSignature::sign(&keys[0], &config).unwrap();
    c.bench_function("file/verify_4KiB_mldsa65", |b| {
        b.iter(|| sig.verify(&config, &trusted).unwrap())
    });
}

criterion_group!(benches, primitives, checkpoints);
criterion_main!(benches);
