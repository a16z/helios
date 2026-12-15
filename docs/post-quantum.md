# Post-quantum notes for Helios

This is a short inventory of where Helios depends on cryptography that a large quantum computer would break, and what the experimental `helios-pq` work does or doesn't change. The short version: Helios verifies Ethereum, and Ethereum's consensus and accounts are not post-quantum, so neither is Helios. What we can harden is the part Helios controls, meaning where it starts from and how it talks to its RPCs.

Status: experimental. Nothing here has been audited.

## Inventory

| Where | Primitive | Broken by Shor? | Changed here? |
|---|---|---|---|
| Sync committee signatures (`ethereum/consensus-core`, `bls12_381`) | BLS12-381 aggregate signatures | Yes | No. This is what the protocol uses, so a light client has to verify it. |
| Block and state commitments (SSZ `tree_hash`, sha256) | SHA-256 Merkle proofs | No (Grover only, which halves the security margin) | No need. |
| Execution proofs (`core/src/execution/proof.rs`, `alloy-trie`) | keccak256 Merkle-Patricia proofs | No (same note) | No need. |
| Ethereum accounts and transactions | secp256k1 ECDSA | Yes | No. Protocol-level. |
| OP Stack unsafe blocks (`opstack/src/lib.rs`, `SequencerCommitment::verify`) | secp256k1 ECDSA by the sequencer key | Yes | No. Set by each OP chain. |
| Weak-subjectivity checkpoint | Trust in config, the data dir, or an HTTPS checkpoint-sync API | Partly: HTTPS relies on classical certificates | Yes. Optional ML-DSA or SLH-DSA signed checkpoints (`--signed-checkpoint`), with k-of-n signers. |
| `helios.toml` | Whatever protects the file system | n/a | Yes. Optional detached signature (`--config-signer`). |
| RPC transport, key exchange | TLS: X25519 or hybrid X25519MLKEM768 | X25519 yes, hybrid no | Yes. `helios pq tls-check`, and `--pq-tls prefer/require`. |
| RPC transport, certificates | TLS certificates (RSA or ECDSA) | Yes, but only a live attacker can exploit it, not a recording | No. Depends on the web PKI. |

## What an attacker with a quantum computer could do

- **Forge sync committee signatures.** That defeats the light client outright. There is nothing a client can do about this short of Ethereum changing its consensus signatures.
- **Forge an OP Stack sequencer signature.** That would make Helios accept a bogus unsafe head on OP chains.
- **Decrypt recorded RPC traffic, if the key exchange was classical.** This can be done later, from recordings made today, and the traffic shows which addresses and contracts a user queried. That is the one threat that applies before such a computer exists, which is why the TLS work is the most practical piece here.
- **Impersonate an HTTPS checkpoint provider** by forging its certificate. A signed checkpoint takes the transport out of the trust decision.

## Notes on the current state (measured, not assumed)

These were measured on one Linux box on 10 Dec 2026.

- The consensus RPC client uses reqwest 0.12 with native-tls. On Linux that means the vendored OpenSSL 3.5.1, which already offers X25519MLKEM768 and negotiated it with Cloudflare. macOS and Windows use the system TLS stacks, which I could not test.
- The execution RPC goes through alloy, which uses reqwest 0.13 with rustls (aws-lc-rs). Even without rustls' `prefer-post-quantum` feature, hybrid-capable servers picked X25519MLKEM768.
- So on Linux the gain from `--pq-tls` is mostly the option to fail closed (`require`) and to behave the same on every platform. It does not switch PQ on for the first time.
- Of the endpoints I checked with `helios pq tls-check`:
  - Cloudflare, Google, publicnode, llamarpc, ankr and ethereum.operationsolarstorm.org negotiated X25519MLKEM768.
  - lightclientdata.org, beaconcha.in's checkpoint sync, Infura, Alchemy and github.com negotiated X25519.
  - This is a snapshot from that day.

## Algorithm choices

- **ML-DSA-65** (FIPS 204) is the default for signers. It has 1952-byte public keys and 3309-byte signatures, and is fast.
- **SLH-DSA-SHA2-128s** (FIPS 205) is there for people who want to rely only on hash functions. It has 32-byte public keys and 7856-byte signatures, verifies quickly, and is slow to sign, which is fine for something you sign occasionally.
- Signers can mix algorithms in one k-of-n set, so a checkpoint can require both an ML-DSA and an SLH-DSA signature.
- Every signature uses a context string (`helios-checkpoint-v1`, `helios-file-v1`) so it can't be replayed into another purpose.

## Cost

From `cargo bench -p helios-pq` on one machine: an 8-vCPU "Intel Xeon Processor" cloud VM (Linux 6.12), Rust 1.94, using the workspace release profile (`opt-level = "z"`, LTO). Medians:

| Operation | ML-DSA-44 | ML-DSA-65 | ML-DSA-87 | SLH-DSA-SHA2-128s |
|---|---|---|---|---|
| derive public key from seed | 353 µs | 573 µs | 886 µs | 48.5 ms |
| sign | 1.04 ms | 1.73 ms | 2.12 ms | 424 ms |
| verify | 220 µs | 373 µs | 593 µs | 399 µs |

Parsing and checking a 2-of-3 ML-DSA-65 signed checkpoint took 1.30 ms. This happens once at startup, so it doesn't matter next to the sync itself.

## Out of scope

- **Post-quantum replacements for BLS or secp256k1 inside Helios.** They would not verify anything Ethereum produces.
- **Encrypting RPC URLs or API keys at rest with ML-KEM.** The file's threat model is local file access, and a KEM doesn't help there; you would still need to store the decryption key next to it.
