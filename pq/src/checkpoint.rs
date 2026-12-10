//! ML-DSA attestations over a checkpoint block root.
//!
//! A weak-subjectivity checkpoint is the one thing a light client has to take on trust. Today
//! Helios gets it from config, from its data directory, or from public checkpoint-sync services
//! over HTTPS. This module lets someone the operator already trusts sign a checkpoint with ML-DSA,
//! so the checkpoint can be checked after it has passed through any number of untrusted hands.
//!
//! It only covers the starting point. Everything after it (sync committee updates) is still
//! verified with BLS12-381, as the protocol requires.

use serde::{Deserialize, Serialize};

use crate::{Algorithm, PqError, PublicKey, SecretKey};

/// ML-DSA context string for checkpoint attestations.
pub const CHECKPOINT_CONTEXT: &[u8] = b"helios-checkpoint-v1";

/// The statement a signer vouches for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointStatement {
    /// Network name as Helios spells it, e.g. `mainnet`.
    pub network: String,
    /// Beacon block root, `0x`-prefixed hex.
    #[serde(with = "hex_b256")]
    pub checkpoint: [u8; 32],
    /// When the signer made the statement, in Unix seconds.
    pub issued_at: u64,
}

impl CheckpointStatement {
    /// Creates a statement.
    pub fn new(network: impl Into<String>, checkpoint: [u8; 32], issued_at: u64) -> Self {
        Self {
            network: network.into(),
            checkpoint,
            issued_at,
        }
    }

    /// The exact bytes that get signed: `len(network) || network || checkpoint || issued_at`,
    /// with the length as one byte and `issued_at` as big-endian u64.
    pub fn signing_bytes(&self) -> Result<Vec<u8>, CheckpointError> {
        let network = self.network.as_bytes();
        let len = u8::try_from(network.len()).map_err(|_| CheckpointError::NetworkNameTooLong)?;
        let mut out = Vec::with_capacity(1 + network.len() + 32 + 8);
        out.push(len);
        out.extend_from_slice(network);
        out.extend_from_slice(&self.checkpoint);
        out.extend_from_slice(&self.issued_at.to_be_bytes());
        Ok(out)
    }
}

/// One signer's signature.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attestation {
    /// Parameter set, e.g. `mldsa65`.
    pub alg: String,
    /// [`PublicKey::key_id`] of the signer.
    pub key_id: String,
    /// Hex-encoded ML-DSA signature.
    pub signature: String,
}

/// A checkpoint statement with one or more signatures. This is the JSON file format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedCheckpoint {
    /// Format version, currently 1.
    pub version: u32,
    #[serde(flatten)]
    pub statement: CheckpointStatement,
    pub signatures: Vec<Attestation>,
}

/// Errors from building or checking a signed checkpoint.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum CheckpointError {
    #[error("unsupported signed checkpoint version {0}")]
    UnsupportedVersion(u32),
    #[error("network name longer than 255 bytes")]
    NetworkNameTooLong,
    #[error("checkpoint is for network `{got}`, expected `{expected}`")]
    WrongNetwork { got: String, expected: String },
    #[error("no valid signature from a trusted key")]
    NoTrustedSignature,
    #[error("only {got} of the required {need} trusted keys signed")]
    NotEnoughSignatures { got: usize, need: usize },
    #[error(
        "threshold must be between 1 and the number of trusted keys ({trusted}), got {threshold}"
    )]
    InvalidThreshold { threshold: usize, trusted: usize },
    #[error("signed checkpoint was issued {age}s ago, older than the allowed {max_age}s")]
    TooOld { age: u64, max_age: u64 },
    #[error("signed checkpoint is dated {ahead}s in the future")]
    FromTheFuture { ahead: u64 },
    #[error(transparent)]
    Pq(#[from] PqError),
}

/// How much clock skew to tolerate for `issued_at` values slightly ahead of local time.
pub const MAX_CLOCK_SKEW_SECS: u64 = 300;

/// What a client requires of a signed checkpoint before it will start from it.
#[derive(Clone, Debug)]
pub struct CheckpointPolicy {
    /// Network the checkpoint must be for.
    pub network: String,
    /// Keys whose signatures count.
    pub trusted: Vec<PublicKey>,
    /// Distinct trusted signatures needed.
    pub threshold: usize,
    /// Reject statements older than this many seconds. A checkpoint that is too old falls
    /// outside the weak subjectivity period, so a signature over it should not be trusted
    /// forever either.
    pub max_age_secs: u64,
}

impl CheckpointPolicy {
    /// Checks signatures, network and age against `now` (Unix seconds). Returns the checkpoint.
    pub fn check(&self, signed: &SignedCheckpoint, now: u64) -> Result<[u8; 32], CheckpointError> {
        let checkpoint = signed.verify_threshold(&self.network, &self.trusted, self.threshold)?;
        let issued_at = signed.statement.issued_at;
        if issued_at > now {
            let ahead = issued_at - now;
            if ahead > MAX_CLOCK_SKEW_SECS {
                return Err(CheckpointError::FromTheFuture { ahead });
            }
        } else if now - issued_at > self.max_age_secs {
            return Err(CheckpointError::TooOld {
                age: now - issued_at,
                max_age: self.max_age_secs,
            });
        }
        Ok(checkpoint)
    }
}

impl SignedCheckpoint {
    /// Signs `statement` with every key in `signers`.
    pub fn sign(
        statement: CheckpointStatement,
        signers: &[&SecretKey],
    ) -> Result<Self, CheckpointError> {
        let msg = statement.signing_bytes()?;
        let signatures = signers
            .iter()
            .map(|sk| {
                let sig = sk.sign(CHECKPOINT_CONTEXT, &msg)?;
                Ok(Attestation {
                    alg: sk.algorithm().to_string(),
                    key_id: sk.public_key().key_id(),
                    signature: hex::encode(sig),
                })
            })
            .collect::<Result<_, PqError>>()?;
        Ok(Self {
            version: 1,
            statement,
            signatures,
        })
    }

    /// Adds a signature from `signer` to an existing file, e.g. when signers sit on different
    /// machines. Signing again with a key that already signed replaces its old signature.
    pub fn add_signature(&mut self, signer: &SecretKey) -> Result<(), CheckpointError> {
        if self.version != 1 {
            return Err(CheckpointError::UnsupportedVersion(self.version));
        }
        let msg = self.statement.signing_bytes()?;
        let sig = signer.sign(CHECKPOINT_CONTEXT, &msg)?;
        let alg = signer.algorithm().to_string();
        let key_id = signer.public_key().key_id();
        self.signatures
            .retain(|a| !(a.alg == alg && a.key_id == key_id));
        self.signatures.push(Attestation {
            alg,
            key_id,
            signature: hex::encode(sig),
        });
        Ok(())
    }

    /// Returns the trusted keys that produced a valid signature, without duplicates.
    pub fn valid_signers<'a>(
        &self,
        trusted: &'a [PublicKey],
    ) -> Result<Vec<&'a PublicKey>, CheckpointError> {
        if self.version != 1 {
            return Err(CheckpointError::UnsupportedVersion(self.version));
        }
        let msg = self.statement.signing_bytes()?;
        let mut signers: Vec<&PublicKey> = Vec::new();
        for att in &self.signatures {
            let Ok(alg) = att.alg.parse::<Algorithm>() else {
                continue;
            };
            let Ok(sig) = hex::decode(&att.signature) else {
                continue;
            };
            let Some(pk) = trusted
                .iter()
                .find(|pk| pk.algorithm() == alg && pk.key_id() == att.key_id)
            else {
                continue;
            };
            if pk.verify(CHECKPOINT_CONTEXT, &msg, &sig).is_ok() && !signers.contains(&pk) {
                signers.push(pk);
            }
        }
        Ok(signers)
    }

    /// Checks that the statement is for `network` and carries at least one valid signature from
    /// a key in `trusted`. Returns the checkpoint.
    pub fn verify(
        &self,
        network: &str,
        trusted: &[PublicKey],
    ) -> Result<[u8; 32], CheckpointError> {
        self.verify_threshold(network, trusted, 1)
    }

    /// Like [`Self::verify`], but requires valid signatures from at least `threshold` distinct
    /// trusted keys (k-of-n).
    pub fn verify_threshold(
        &self,
        network: &str,
        trusted: &[PublicKey],
        threshold: usize,
    ) -> Result<[u8; 32], CheckpointError> {
        if threshold == 0 || threshold > trusted.len() {
            return Err(CheckpointError::InvalidThreshold {
                threshold,
                trusted: trusted.len(),
            });
        }
        if self.statement.network != network {
            return Err(CheckpointError::WrongNetwork {
                got: self.statement.network.clone(),
                expected: network.to_owned(),
            });
        }
        let got = self.valid_signers(trusted)?.len();
        if got == 0 {
            return Err(CheckpointError::NoTrustedSignature);
        }
        if got < threshold {
            return Err(CheckpointError::NotEnoughSignatures {
                got,
                need: threshold,
            });
        }
        Ok(self.statement.checkpoint)
    }

    /// Parses the JSON format.
    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }

    /// Serializes to pretty JSON.
    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("serializing plain data cannot fail")
    }
}

mod hex_b256 {
    use serde::{de::Error, Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(v: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&format!("0x{}", hex::encode(v)))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        let s = String::deserialize(d)?;
        let bytes = hex::decode(s.strip_prefix("0x").unwrap_or(&s)).map_err(D::Error::custom)?;
        bytes
            .try_into()
            .map_err(|_| D::Error::custom("checkpoint must be 32 bytes"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: [u8; 32] = [0x11; 32];

    fn key(fill: u8) -> SecretKey {
        SecretKey::from_seed(Algorithm::MlDsa65, [fill; 32])
    }

    fn signed(signers: &[&SecretKey]) -> SignedCheckpoint {
        SignedCheckpoint::sign(
            CheckpointStatement::new("mainnet", ROOT, 1_700_000_000),
            signers,
        )
        .unwrap()
    }

    #[test]
    fn verifies_and_survives_json() {
        let sk = key(1);
        let file = signed(&[&sk]).to_json();
        assert!(file.contains("\"checkpoint\": \"0x1111"), "{file}");
        let parsed = SignedCheckpoint::from_json(&file).unwrap();
        assert_eq!(parsed.verify("mainnet", &[sk.public_key()]).unwrap(), ROOT);
    }

    #[test]
    fn rejects_untrusted_signers_and_wrong_network() {
        let s = signed(&[&key(1)]);
        assert_eq!(
            s.verify("mainnet", &[key(2).public_key()]),
            Err(CheckpointError::NoTrustedSignature)
        );
        assert!(matches!(
            s.verify("sepolia", &[key(1).public_key()]),
            Err(CheckpointError::WrongNetwork { .. })
        ));
    }

    #[test]
    fn any_edit_to_the_statement_breaks_the_signature() {
        let pk = [key(1).public_key()];
        let base = signed(&[&key(1)]);

        let mut s = base.clone();
        s.statement.checkpoint[31] ^= 1;
        assert_eq!(
            s.verify("mainnet", &pk),
            Err(CheckpointError::NoTrustedSignature)
        );

        let mut s = base.clone();
        s.statement.issued_at += 1;
        assert_eq!(
            s.verify("mainnet", &pk),
            Err(CheckpointError::NoTrustedSignature)
        );

        // Same network check passes, but the signed bytes say "mainnet".
        let mut s = base;
        s.statement.network = "sepolia".into();
        assert_eq!(
            s.verify("sepolia", &pk),
            Err(CheckpointError::NoTrustedSignature)
        );
    }

    #[test]
    fn signature_from_another_context_is_rejected() {
        let sk = key(1);
        let statement = CheckpointStatement::new("mainnet", ROOT, 1);
        let sig = sk
            .sign(b"some-other-protocol", &statement.signing_bytes().unwrap())
            .unwrap();
        let s = SignedCheckpoint {
            version: 1,
            statement,
            signatures: vec![Attestation {
                alg: "mldsa65".into(),
                key_id: sk.public_key().key_id(),
                signature: hex::encode(sig),
            }],
        };
        assert_eq!(
            s.verify("mainnet", &[sk.public_key()]),
            Err(CheckpointError::NoTrustedSignature)
        );
    }

    #[test]
    fn duplicate_signatures_count_once_and_garbage_is_skipped() {
        let sk = key(1);
        let mut s = signed(&[&sk, &sk]);
        s.signatures.push(Attestation {
            alg: "nope".into(),
            key_id: "00".into(),
            signature: "zz".into(),
        });
        assert_eq!(s.valid_signers(&[sk.public_key()]).unwrap().len(), 1);
    }

    #[test]
    fn unknown_version_is_rejected() {
        let mut s = signed(&[&key(1)]);
        s.version = 2;
        assert_eq!(
            s.verify("mainnet", &[key(1).public_key()]),
            Err(CheckpointError::UnsupportedVersion(2))
        );
    }

    #[test]
    fn threshold_counts_distinct_trusted_signers() {
        let (a, b, c) = (key(1), key(2), key(3));
        let trusted = [a.public_key(), b.public_key(), c.public_key()];

        // a signs twice, which must not count as two.
        let s = signed(&[&a, &a]);
        assert_eq!(
            s.verify_threshold("mainnet", &trusted, 2),
            Err(CheckpointError::NotEnoughSignatures { got: 1, need: 2 })
        );

        let s = signed(&[&a, &c]);
        assert_eq!(s.verify_threshold("mainnet", &trusted, 2).unwrap(), ROOT);
        assert!(matches!(
            s.verify_threshold("mainnet", &trusted, 3),
            Err(CheckpointError::NotEnoughSignatures { got: 2, need: 3 })
        ));
    }

    #[test]
    fn signatures_from_untrusted_keys_do_not_count() {
        let (a, outsider) = (key(1), key(9));
        let trusted = [a.public_key(), key(2).public_key()];
        let s = signed(&[&a, &outsider]);
        assert!(matches!(
            s.verify_threshold("mainnet", &trusted, 2),
            Err(CheckpointError::NotEnoughSignatures { got: 1, need: 2 })
        ));
    }

    #[test]
    fn threshold_must_be_satisfiable() {
        let s = signed(&[&key(1)]);
        let trusted = [key(1).public_key()];
        assert!(matches!(
            s.verify_threshold("mainnet", &trusted, 0),
            Err(CheckpointError::InvalidThreshold { .. })
        ));
        assert!(matches!(
            s.verify_threshold("mainnet", &trusted, 2),
            Err(CheckpointError::InvalidThreshold { .. })
        ));
    }

    #[test]
    fn cosigning_adds_or_replaces_a_signature() {
        let (a, b) = (key(1), key(2));
        let trusted = [a.public_key(), b.public_key()];
        let mut s = SignedCheckpoint::from_json(&signed(&[&a]).to_json()).unwrap();
        s.add_signature(&b).unwrap();
        assert_eq!(s.verify_threshold("mainnet", &trusted, 2).unwrap(), ROOT);

        s.add_signature(&b).unwrap();
        assert_eq!(s.signatures.len(), 2);
    }

    fn policy(threshold: usize) -> CheckpointPolicy {
        CheckpointPolicy {
            network: "mainnet".into(),
            trusted: vec![key(1).public_key(), key(2).public_key()],
            threshold,
            max_age_secs: 1_209_600,
        }
    }

    #[test]
    fn policy_accepts_fresh_checkpoints() {
        let s = signed(&[&key(1)]);
        let now = 1_700_000_000 + 3600;
        assert_eq!(policy(1).check(&s, now).unwrap(), ROOT);
        assert!(matches!(
            policy(2).check(&s, now),
            Err(CheckpointError::NotEnoughSignatures { .. })
        ));
    }

    #[test]
    fn policy_rejects_stale_and_future_checkpoints() {
        let s = signed(&[&key(1)]);
        let issued = 1_700_000_000;
        assert_eq!(
            policy(1).check(&s, issued + 1_209_601),
            Err(CheckpointError::TooOld {
                age: 1_209_601,
                max_age: 1_209_600
            })
        );
        assert!(policy(1).check(&s, issued + 1_209_600).is_ok());

        // A little skew is fine, a lot is not.
        assert!(policy(1).check(&s, issued - MAX_CLOCK_SKEW_SECS).is_ok());
        assert_eq!(
            policy(1).check(&s, issued - MAX_CLOCK_SKEW_SECS - 1),
            Err(CheckpointError::FromTheFuture {
                ahead: MAX_CLOCK_SKEW_SECS + 1
            })
        );
    }
}
