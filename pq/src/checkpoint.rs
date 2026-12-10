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
    #[error(transparent)]
    Pq(#[from] PqError),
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
        if self.statement.network != network {
            return Err(CheckpointError::WrongNetwork {
                got: self.statement.network.clone(),
                expected: network.to_owned(),
            });
        }
        if self.valid_signers(trusted)?.is_empty() {
            return Err(CheckpointError::NoTrustedSignature);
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
}
