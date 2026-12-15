//! Detached signatures over whole files, e.g. `helios.toml`.
//!
//! The config decides which RPCs Helios talks to and which checkpoint signers it trusts, so on a
//! managed machine it can be worth pinning it to a key. The signature lives next to the file as
//! `<file>.sig` (JSON) and covers the exact bytes of the file.

use serde::{Deserialize, Serialize};

use crate::{Algorithm, PqError, PublicKey, SecretKey};

/// ML-DSA / SLH-DSA context string for file signatures.
pub const FILE_CONTEXT: &[u8] = b"helios-file-v1";

/// A detached signature, as stored in `<file>.sig`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetachedSignature {
    /// Format version, currently 1.
    pub version: u32,
    pub alg: String,
    pub key_id: String,
    /// Hex-encoded signature.
    pub signature: String,
}

/// Errors from checking a detached signature.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum DetachedError {
    #[error("unsupported signature file version {0}")]
    UnsupportedVersion(u32),
    #[error("signed by key {0}, which is not trusted")]
    UntrustedKey(String),
    #[error("signature is not valid hex")]
    BadHex,
    #[error(transparent)]
    Pq(#[from] PqError),
}

impl DetachedSignature {
    /// Signs `contents`.
    pub fn sign(signer: &SecretKey, contents: &[u8]) -> Result<Self, PqError> {
        Ok(Self {
            version: 1,
            alg: signer.algorithm().to_string(),
            key_id: signer.public_key().key_id(),
            signature: hex::encode(signer.sign(FILE_CONTEXT, contents)?),
        })
    }

    /// Checks the signature over `contents` against `trusted`, returning the key that signed.
    pub fn verify<'a>(
        &self,
        contents: &[u8],
        trusted: &'a [PublicKey],
    ) -> Result<&'a PublicKey, DetachedError> {
        if self.version != 1 {
            return Err(DetachedError::UnsupportedVersion(self.version));
        }
        let alg: Algorithm = self.alg.parse()?;
        let pk = trusted
            .iter()
            .find(|pk| pk.algorithm() == alg && pk.key_id() == self.key_id)
            .ok_or_else(|| DetachedError::UntrustedKey(self.key_id.clone()))?;
        let sig = hex::decode(&self.signature).map_err(|_| DetachedError::BadHex)?;
        pk.verify(FILE_CONTEXT, contents, &sig)?;
        Ok(pk)
    }

    pub fn from_json(s: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(s)
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string_pretty(self).expect("serializing plain data cannot fail")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(fill: u8) -> SecretKey {
        SecretKey::from_seed(Algorithm::MlDsa44, [fill; 32])
    }

    #[test]
    fn signs_and_verifies_exact_bytes() {
        let sk = key(1);
        let file = b"[mainnet]\nconsensus_rpc = \"https://example.org\"\n";
        let sig =
            DetachedSignature::from_json(&DetachedSignature::sign(&sk, file).unwrap().to_json())
                .unwrap();
        let trusted = [key(2).public_key(), sk.public_key()];
        assert_eq!(sig.verify(file, &trusted).unwrap(), &trusted[1]);

        // One byte of whitespace is enough to fail.
        let mut edited = file.to_vec();
        edited.push(b'\n');
        assert_eq!(
            sig.verify(&edited, &trusted),
            Err(DetachedError::Pq(PqError::BadSignature))
        );
    }

    #[test]
    fn untrusted_signer_and_other_contexts_fail() {
        let sk = key(1);
        let sig = DetachedSignature::sign(&sk, b"x").unwrap();
        assert!(matches!(
            sig.verify(b"x", &[key(2).public_key()]),
            Err(DetachedError::UntrustedKey(_))
        ));

        // A checkpoint signature over the same bytes must not pass as a file signature.
        let forged = DetachedSignature {
            signature: hex::encode(
                sk.sign(crate::checkpoint::CHECKPOINT_CONTEXT, b"x")
                    .unwrap(),
            ),
            ..sig.clone()
        };
        assert!(forged.verify(b"x", &[sk.public_key()]).is_err());

        let mut v2 = sig;
        v2.version = 2;
        assert_eq!(
            v2.verify(b"x", &[sk.public_key()]),
            Err(DetachedError::UnsupportedVersion(2))
        );
    }
}
