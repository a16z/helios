# helios-pq

Experimental post-quantum helpers for Helios. Not published, and not part of upstream Helios.

Ethereum is not post-quantum: Helios checks sync committee BLS12-381 signatures, and accounts
are secp256k1. This crate does not change that. It adds ML-DSA (FIPS 204) signing for things a
Helios operator controls, like vouching for a checkpoint, so those don't also rest on elliptic
curves.

ML-DSA comes from the RustCrypto [`ml-dsa`](https://crates.io/crates/ml-dsa) crate. All three
parameter sets are supported; ML-DSA-65 is the default. SLH-DSA-SHA2-128s comes from
[`slh-dsa`](https://crates.io/crates/slh-dsa). Its secret key file holds a 32-byte seed that
the three FIPS 205 key generation inputs are derived from, so the secret file format is specific
to this crate. Public keys and signatures are plain FIPS 205.

Modules:

- `checkpoint` - signed checkpoint format, k-of-n verification, `CheckpointPolicy`.
- `detached` - detached signatures over files (`helios.toml.sig`).
- `tls` (feature `tls`) - handshake probe and reqwest client builders with a PQ TLS policy.

Benchmarks: `cargo bench -p helios-pq`.

Text formats:

- public key: `mldsa65:<hex>` (1952 bytes for ML-DSA-65), `slhdsa-sha2-128s:<hex>` (32 bytes)
- secret key: `mldsa65-secret:<hex 32-byte seed>`

Secret keys are stored as the 32-byte FIPS 204 seed, which is enough to rebuild the pair.
Signing is hedged (fresh randomness per signature, FIPS 204 Algorithm 2), and every signature is
bound to a context string so a signature made for one purpose can't be replayed for another.
