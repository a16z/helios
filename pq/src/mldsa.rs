use std::{fmt, str::FromStr};

use ml_dsa::{
    EncodedVerifyingKey, KeyExport, MlDsa44, MlDsa65, MlDsa87, MlDsaParams, Seed, Signature,
    SigningKey, VerifyingKey, B32,
};
use sha2::{Digest, Sha256};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

/// A signature parameter set: ML-DSA from FIPS 204, or SLH-DSA from FIPS 205.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Algorithm {
    /// NIST security category 2.
    MlDsa44,
    /// NIST security category 3. The default.
    #[default]
    MlDsa65,
    /// NIST security category 5.
    MlDsa87,
    /// SLH-DSA-SHA2-128s, NIST security category 1. Hash-based; see [`crate::slhdsa`].
    SlhDsaSha2_128s,
}

impl Algorithm {
    /// Every supported parameter set.
    pub const ALL: [Self; 4] = [
        Self::MlDsa44,
        Self::MlDsa65,
        Self::MlDsa87,
        Self::SlhDsaSha2_128s,
    ];

    /// Short name used in text encodings, e.g. `mldsa65`.
    pub const fn name(self) -> &'static str {
        match self {
            Self::MlDsa44 => "mldsa44",
            Self::MlDsa65 => "mldsa65",
            Self::MlDsa87 => "mldsa87",
            Self::SlhDsaSha2_128s => "slhdsa-sha2-128s",
        }
    }

    /// COSE algorithm identifier (RFC 9964) for the ML-DSA sets. `None` for SLH-DSA, which
    /// this crate does not map to a COSE value.
    pub const fn cose_id(self) -> Option<i64> {
        match self {
            Self::MlDsa44 => Some(-48),
            Self::MlDsa65 => Some(-49),
            Self::MlDsa87 => Some(-50),
            Self::SlhDsaSha2_128s => None,
        }
    }

    /// Encoded public key length in bytes.
    pub const fn public_key_len(self) -> usize {
        match self {
            Self::MlDsa44 => 1312,
            Self::MlDsa65 => 1952,
            Self::MlDsa87 => 2592,
            Self::SlhDsaSha2_128s => crate::slhdsa::PUBLIC_KEY_LEN,
        }
    }

    /// Encoded signature length in bytes.
    pub const fn signature_len(self) -> usize {
        match self {
            Self::MlDsa44 => 2420,
            Self::MlDsa65 => 3309,
            Self::MlDsa87 => 4627,
            Self::SlhDsaSha2_128s => crate::slhdsa::SIGNATURE_LEN,
        }
    }
}

impl fmt::Display for Algorithm {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for Algorithm {
    type Err = PqError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|a| a.name().eq_ignore_ascii_case(s))
            .ok_or_else(|| PqError::UnknownAlgorithm(s.to_owned()))
    }
}

/// Errors from key handling and verification.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PqError {
    #[error("unknown algorithm `{0}`")]
    UnknownAlgorithm(String),
    #[error("malformed key: {0}")]
    MalformedKey(&'static str),
    #[error("{what} has length {got}, expected {expected}")]
    BadLength {
        what: &'static str,
        got: usize,
        expected: usize,
    },
    #[error("context string is longer than 255 bytes")]
    ContextTooLong,
    #[error("signature does not verify")]
    BadSignature,
    #[error("system randomness unavailable")]
    Randomness,
}

/// An ML-DSA secret key, stored as its 32-byte FIPS 204 seed.
///
/// The seed is all that is needed to rebuild the key pair (FIPS 204, Algorithm 6), and it is far
/// smaller than the expanded key, so it is what gets written to disk. The seed is wiped when
/// the key is dropped, and the crates doing the actual signing are built with their `zeroize`
/// features so their expanded keys are wiped too.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct SecretKey {
    #[zeroize(skip)]
    alg: Algorithm,
    seed: [u8; 32],
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecretKey")
            .field("alg", &self.alg)
            .finish_non_exhaustive()
    }
}

impl SecretKey {
    /// Generates a key from system randomness.
    pub fn generate(alg: Algorithm) -> Result<Self, PqError> {
        let mut seed = [0u8; 32];
        getrandom::fill(&mut seed).map_err(|_| PqError::Randomness)?;
        Ok(Self { alg, seed })
    }

    /// Rebuilds a key from its seed.
    pub const fn from_seed(alg: Algorithm, seed: [u8; 32]) -> Self {
        Self { alg, seed }
    }

    /// Returns the parameter set.
    pub const fn algorithm(&self) -> Algorithm {
        self.alg
    }

    /// Returns the seed. Treat it like the key itself.
    pub const fn seed(&self) -> &[u8; 32] {
        &self.seed
    }

    /// Derives the public key.
    pub fn public_key(&self) -> PublicKey {
        fn derive<P: MlDsaParams>(seed: &[u8; 32]) -> Vec<u8> {
            let sk = SigningKey::<P>::from_seed(&Seed::from(*seed));
            sk.expanded_key().verifying_key().to_bytes().to_vec()
        }
        let bytes = match self.alg {
            Algorithm::MlDsa44 => derive::<MlDsa44>(&self.seed),
            Algorithm::MlDsa65 => derive::<MlDsa65>(&self.seed),
            Algorithm::MlDsa87 => derive::<MlDsa87>(&self.seed),
            Algorithm::SlhDsaSha2_128s => crate::slhdsa::public_key(&self.seed),
        };
        PublicKey {
            alg: self.alg,
            bytes,
        }
    }

    /// Signs `msg` under the domain-separation string `ctx` with hedged randomness
    /// (FIPS 204, Algorithm 2).
    pub fn sign(&self, ctx: &[u8], msg: &[u8]) -> Result<Vec<u8>, PqError> {
        let mut rnd = [0u8; 32];
        getrandom::fill(&mut rnd).map_err(|_| PqError::Randomness)?;
        self.sign_with_rnd(ctx, msg, rnd)
    }

    /// Signs with caller-chosen randomness. An all-zero `rnd` gives the deterministic variant.
    /// SLH-DSA uses the first 16 bytes of `rnd`.
    pub fn sign_with_rnd(&self, ctx: &[u8], msg: &[u8], rnd: [u8; 32]) -> Result<Vec<u8>, PqError> {
        fn sign<P: MlDsaParams>(seed: &[u8; 32], ctx: &[u8], msg: &[u8], rnd: [u8; 32]) -> Vec<u8> {
            let sk = SigningKey::<P>::from_seed(&Seed::from(*seed));
            // M' = 0 || len(ctx) || ctx || M, the pure (non-prehash) encoding.
            let prefix = [0u8, ctx.len() as u8];
            let sig = sk
                .expanded_key()
                .sign_internal(&[&prefix, ctx, msg], &B32::from(rnd));
            sig.encode().to_vec()
        }
        let ctx_len = ctx.len();
        if ctx_len > 255 {
            return Err(PqError::ContextTooLong);
        }
        Ok(match self.alg {
            Algorithm::MlDsa44 => sign::<MlDsa44>(&self.seed, ctx, msg, rnd),
            Algorithm::MlDsa65 => sign::<MlDsa65>(&self.seed, ctx, msg, rnd),
            Algorithm::MlDsa87 => sign::<MlDsa87>(&self.seed, ctx, msg, rnd),
            Algorithm::SlhDsaSha2_128s => crate::slhdsa::sign(&self.seed, ctx, msg, rnd),
        })
    }

    /// Encodes as `<alg>-secret:<hex seed>`. The string is wiped on drop.
    pub fn to_text(&self) -> Zeroizing<String> {
        Zeroizing::new(format!("{}-secret:{}", self.alg, hex::encode(self.seed)))
    }

    /// Parses the output of [`to_text`](Self::to_text). Surrounding whitespace is ignored.
    pub fn from_text(s: &str) -> Result<Self, PqError> {
        let (alg, hex_seed) = s
            .trim()
            .split_once("-secret:")
            .ok_or(PqError::MalformedKey("missing `-secret:`"))?;
        let alg: Algorithm = alg.parse()?;
        let seed = Zeroizing::new(
            hex::decode(hex_seed).map_err(|_| PqError::MalformedKey("seed is not hex"))?,
        );
        let seed: [u8; 32] = seed.as_slice().try_into().map_err(|_| PqError::BadLength {
            what: "seed",
            got: seed.len(),
            expected: 32,
        })?;
        Ok(Self { alg, seed })
    }
}

/// An ML-DSA public key in its FIPS 204 encoding.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PublicKey {
    alg: Algorithm,
    bytes: Vec<u8>,
}

impl PublicKey {
    /// Wraps an encoded public key, checking its length.
    pub fn from_bytes(alg: Algorithm, bytes: Vec<u8>) -> Result<Self, PqError> {
        if bytes.len() != alg.public_key_len() {
            return Err(PqError::BadLength {
                what: "public key",
                got: bytes.len(),
                expected: alg.public_key_len(),
            });
        }
        Ok(Self { alg, bytes })
    }

    /// Returns the parameter set.
    pub const fn algorithm(&self) -> Algorithm {
        self.alg
    }

    /// Returns the encoded key.
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// A short identifier: the first 8 bytes of SHA-256 over the encoded key, in hex.
    pub fn key_id(&self) -> String {
        hex::encode(&Sha256::digest(&self.bytes)[..8])
    }

    /// Verifies `sig` over `msg` under the domain-separation string `ctx`.
    pub fn verify(&self, ctx: &[u8], msg: &[u8], sig: &[u8]) -> Result<(), PqError> {
        fn verify<P: MlDsaParams>(pk: &[u8], ctx: &[u8], msg: &[u8], sig: &[u8]) -> bool {
            let Ok(enc) = EncodedVerifyingKey::<P>::try_from(pk) else {
                return false;
            };
            let Ok(sig) = Signature::<P>::try_from(sig) else {
                return false;
            };
            VerifyingKey::<P>::decode(&enc).verify_with_context(msg, ctx, &sig)
        }
        if ctx.len() > 255 {
            return Err(PqError::ContextTooLong);
        }
        if sig.len() != self.alg.signature_len() {
            return Err(PqError::BadLength {
                what: "signature",
                got: sig.len(),
                expected: self.alg.signature_len(),
            });
        }
        let ok = match self.alg {
            Algorithm::MlDsa44 => verify::<MlDsa44>(&self.bytes, ctx, msg, sig),
            Algorithm::MlDsa65 => verify::<MlDsa65>(&self.bytes, ctx, msg, sig),
            Algorithm::MlDsa87 => verify::<MlDsa87>(&self.bytes, ctx, msg, sig),
            Algorithm::SlhDsaSha2_128s => crate::slhdsa::verify(&self.bytes, ctx, msg, sig),
        };
        ok.then_some(()).ok_or(PqError::BadSignature)
    }

    /// Encodes as `<alg>:<hex key>`.
    pub fn to_text(&self) -> String {
        format!("{}:{}", self.alg, hex::encode(&self.bytes))
    }

    /// Parses the output of [`to_text`](Self::to_text). Surrounding whitespace is ignored.
    pub fn from_text(s: &str) -> Result<Self, PqError> {
        let (alg, hex_key) = s
            .trim()
            .split_once(':')
            .ok_or(PqError::MalformedKey("missing `<alg>:` prefix"))?;
        let alg: Algorithm = alg.parse()?;
        let bytes = hex::decode(hex_key).map_err(|_| PqError::MalformedKey("key is not hex"))?;
        Self::from_bytes(alg, bytes)
    }
}

impl FromStr for PublicKey {
    type Err = PqError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_text(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CTX: &[u8] = b"helios-test";

    #[test]
    fn round_trip_every_parameter_set() {
        for alg in Algorithm::ALL {
            let sk = SecretKey::generate(alg).unwrap();
            let pk = sk.public_key();
            assert_eq!(pk.as_bytes().len(), alg.public_key_len());
            let sig = sk.sign(CTX, b"hello").unwrap();
            assert_eq!(sig.len(), alg.signature_len(), "{alg}");
            pk.verify(CTX, b"hello", &sig).unwrap();
            assert_eq!(pk.verify(CTX, b"hellp", &sig), Err(PqError::BadSignature));
            assert_eq!(
                pk.verify(b"other", b"hello", &sig),
                Err(PqError::BadSignature)
            );
        }
    }

    #[test]
    fn hedged_signatures_differ_but_both_verify() {
        let sk = SecretKey::generate(Algorithm::MlDsa65).unwrap();
        let a = sk.sign(CTX, b"m").unwrap();
        let b = sk.sign(CTX, b"m").unwrap();
        assert_ne!(a, b);
        sk.public_key().verify(CTX, b"m", &a).unwrap();
        sk.public_key().verify(CTX, b"m", &b).unwrap();
    }

    #[test]
    fn zero_rnd_matches_the_deterministic_variant() {
        // Cross-checks the M' construction in `sign_with_rnd` against the crate's own
        // deterministic ML-DSA.Sign.
        let seed = [7u8; 32];
        let ours = SecretKey::from_seed(Algorithm::MlDsa65, seed)
            .sign_with_rnd(CTX, b"m", [0; 32])
            .unwrap();
        let theirs = SigningKey::<MlDsa65>::from_seed(&Seed::from(seed))
            .expanded_key()
            .sign_deterministic(b"m", CTX)
            .unwrap()
            .encode()
            .to_vec();
        assert_eq!(ours, theirs);
    }

    #[test]
    fn rejects_tampered_and_truncated_signatures() {
        let sk = SecretKey::from_seed(Algorithm::MlDsa44, [1; 32]);
        let pk = sk.public_key();
        let mut sig = sk.sign(CTX, b"m").unwrap();
        sig[100] ^= 1;
        assert_eq!(pk.verify(CTX, b"m", &sig), Err(PqError::BadSignature));
        assert!(matches!(
            pk.verify(CTX, b"m", &sig[..10]),
            Err(PqError::BadLength { .. })
        ));
    }

    #[test]
    fn context_longer_than_255_is_rejected() {
        let sk = SecretKey::from_seed(Algorithm::MlDsa65, [2; 32]);
        assert_eq!(sk.sign(&[0; 256], b"m"), Err(PqError::ContextTooLong));
        assert!(sk.sign(&[0; 255], b"m").is_ok());
    }

    #[test]
    fn text_encodings_round_trip() {
        let sk = SecretKey::from_seed(Algorithm::MlDsa87, [3; 32]);
        assert_eq!(
            SecretKey::from_text(&format!(" {}\n", sk.to_text().as_str())).unwrap(),
            sk
        );
        let pk = sk.public_key();
        assert_eq!(pk.to_text().parse::<PublicKey>().unwrap(), pk);
        assert_eq!(pk.key_id().len(), 16);

        assert!(matches!(
            "mldsa65:abcd".parse::<PublicKey>(),
            Err(PqError::BadLength {
                what: "public key",
                ..
            })
        ));
        assert_eq!(
            "rsa:00".parse::<PublicKey>(),
            Err(PqError::UnknownAlgorithm("rsa".into()))
        );
        assert!(SecretKey::from_text("mldsa65-secret:zz").is_err());
    }

    #[test]
    fn slh_dsa_keys_are_stable_and_signatures_are_fips_205() {
        let sk = SecretKey::from_seed(Algorithm::SlhDsaSha2_128s, [5; 32]);
        let pk = sk.public_key();
        // Same seed, same key.
        assert_eq!(
            SecretKey::from_seed(Algorithm::SlhDsaSha2_128s, [5; 32]).public_key(),
            pk
        );
        assert_ne!(
            SecretKey::from_seed(Algorithm::SlhDsaSha2_128s, [6; 32]).public_key(),
            pk
        );

        // Deterministic signing is reproducible, hedged signing is not.
        let d1 = sk.sign_with_rnd(CTX, b"m", [0; 32]).unwrap();
        let d2 = sk.sign_with_rnd(CTX, b"m", [0; 32]).unwrap();
        assert_eq!(d1, d2);
        let h = sk.sign_with_rnd(CTX, b"m", [9; 32]).unwrap();
        assert_ne!(d1, h);
        pk.verify(CTX, b"m", &h).unwrap();

        // Check against the slh-dsa crate's own verifier, outside our wrapper.
        use slh_dsa::{Sha2_128s, Signature as SlhSig, VerifyingKey as SlhVk};
        let vk = SlhVk::<Sha2_128s>::try_from(pk.as_bytes()).unwrap();
        let sig = SlhSig::<Sha2_128s>::try_from(d1.as_slice()).unwrap();
        vk.try_verify_with_context(b"m", CTX, &sig).unwrap();
        assert!(vk.try_verify_with_context(b"m", b"other", &sig).is_err());

        assert_eq!(
            "SLHDSA-SHA2-128S".parse::<Algorithm>().unwrap(),
            Algorithm::SlhDsaSha2_128s
        );
        assert_eq!(
            SecretKey::from_text(&sk.to_text()).unwrap().algorithm(),
            Algorithm::SlhDsaSha2_128s
        );
    }

    #[test]
    fn secret_material_is_wiped() {
        fn wipes_on_drop<T: ZeroizeOnDrop>() {}
        wipes_on_drop::<SecretKey>();
        wipes_on_drop::<Zeroizing<String>>();

        let mut sk = SecretKey::from_seed(Algorithm::MlDsa65, [0xab; 32]);
        sk.zeroize();
        assert_eq!(sk.seed(), &[0; 32]);
        // The algorithm is not secret and is left alone.
        assert_eq!(sk.algorithm(), Algorithm::MlDsa65);
    }

    #[test]
    fn debug_does_not_print_the_seed() {
        let sk = SecretKey::from_seed(Algorithm::MlDsa65, [0xab; 32]);
        assert!(!format!("{sk:?}").contains("ab"));
    }
}
