//! Cross-checks against an independent ML-DSA implementation.
//!
//! `fixtures/mldsa_passkeys.json` was generated with the from-scratch Rust ML-DSA in
//! <https://github.com/shubhxho/mldsa-passkeys> (`rust/`, commit b25ab1d), which shares no code
//! with the RustCrypto `ml-dsa` crate used here. Same seed and same signing randomness must give
//! byte-identical keys and signatures, since ML-DSA key generation and signing are deterministic
//! given those inputs.

use helios_pq::{Algorithm, PublicKey, SecretKey};
use serde_json::Value;

fn fixture() -> Value {
    serde_json::from_str(include_str!("fixtures/mldsa_passkeys.json")).unwrap()
}

fn bytes32(v: &Value) -> [u8; 32] {
    hex::decode(v.as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap()
}

#[test]
fn matches_independent_implementation() {
    let fx = fixture();
    let ctx = fx["context"].as_str().unwrap().as_bytes();
    let msg = fx["message"].as_str().unwrap().as_bytes();
    let vectors = fx["vectors"].as_array().unwrap();
    assert_eq!(vectors.len(), 3);

    for v in vectors {
        let alg: Algorithm = v["alg"].as_str().unwrap().parse().unwrap();
        let their_pk = hex::decode(v["public_key"].as_str().unwrap()).unwrap();
        let their_sig = hex::decode(v["signature"].as_str().unwrap()).unwrap();

        let sk = SecretKey::from_seed(alg, bytes32(&v["seed"]));
        let pk = sk.public_key();
        assert_eq!(pk.as_bytes(), &their_pk[..], "{alg}: public keys differ");

        let ours = sk.sign_with_rnd(ctx, msg, bytes32(&v["rnd"])).unwrap();
        assert_eq!(ours, their_sig, "{alg}: signatures differ");

        let their_pk = PublicKey::from_bytes(alg, their_pk).unwrap();
        their_pk.verify(ctx, msg, &their_sig).unwrap();
        assert!(their_pk
            .verify(b"helios-interop2", msg, &their_sig)
            .is_err());
    }
}
