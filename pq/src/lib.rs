//! Experimental post-quantum helpers for Helios.
//!
//! Helios verifies Ethereum consensus with BLS12-381 sync committee signatures, and Ethereum
//! accounts use secp256k1. Neither is post-quantum and nothing in this crate changes that. What it
//! does provide is ML-DSA (FIPS 204) and SLH-DSA (FIPS 205) signing for things Helios itself controls, such as attesting
//! to a checkpoint, so that trust in those does not also rest on elliptic curves.

mod mldsa;
pub mod slhdsa;
pub use mldsa::{Algorithm, PqError, PublicKey, SecretKey};

pub mod checkpoint;
pub mod detached;
pub use checkpoint::{CheckpointError, CheckpointPolicy, CheckpointStatement, SignedCheckpoint};
pub use detached::{DetachedError, DetachedSignature};

#[cfg(feature = "tls")]
pub mod tls;
