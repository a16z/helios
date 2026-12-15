//! SLH-DSA (FIPS 205) support, using the SLH-DSA-SHA2-128s parameter set.
//!
//! SLH-DSA rests only on the security of the hash function, which makes it the conservative
//! choice for a long-lived trust anchor such as a checkpoint signer. The price is size and
//! signing time: a 128s signature is 7856 bytes and signing is slow, while verifying is quick.
//! For signing a checkpoint now and then that is a fair trade.
//!
//! Key files keep the same 32-byte seed format as ML-DSA. FIPS 205 key generation takes three
//! random n-byte values (SK.seed, SK.prf, PK.seed); we derive them from the seed with SHA-512
//! under a fixed label. Public keys and signatures are plain FIPS 205, but the secret key file is
//! specific to this crate.

use sha2::{Digest, Sha512};
use slh_dsa::{Sha2_128s, Signature, SigningKey, VerifyingKey};

/// n for SLH-DSA-SHA2-128s.
const N: usize = 16;

pub(crate) const PUBLIC_KEY_LEN: usize = 2 * N;
pub(crate) const SIGNATURE_LEN: usize = 7856;

const KEYGEN_LABEL: &[u8] = b"helios-pq slh-dsa-sha2-128s keygen v1";

fn signing_key(seed: &[u8; 32]) -> SigningKey<Sha2_128s> {
    let mut h = Sha512::new();
    h.update(KEYGEN_LABEL);
    h.update(seed);
    let wide = h.finalize();
    SigningKey::<Sha2_128s>::slh_keygen_internal(&wide[..N], &wide[N..2 * N], &wide[2 * N..3 * N])
}

pub(crate) fn public_key(seed: &[u8; 32]) -> Vec<u8> {
    let sk = signing_key(seed);
    let vk: &VerifyingKey<Sha2_128s> = sk.as_ref();
    vk.to_vec()
}

/// Signs with the pure FIPS 205 encoding. An all-zero `rnd` gives the deterministic variant
/// (opt_rand = PK.seed), otherwise its first n bytes are the randomizer.
pub(crate) fn sign(seed: &[u8; 32], ctx: &[u8], msg: &[u8], rnd: [u8; 32]) -> Vec<u8> {
    let sk = signing_key(seed);
    let opt_rand = (rnd != [0; 32]).then_some(&rnd[..N]);
    sk.try_sign_with_context(msg, ctx, opt_rand)
        .expect("context length is checked by the caller")
        .to_vec()
}

pub(crate) fn verify(pk: &[u8], ctx: &[u8], msg: &[u8], sig: &[u8]) -> bool {
    let Ok(vk) = VerifyingKey::<Sha2_128s>::try_from(pk) else {
        return false;
    };
    let Ok(sig) = Signature::<Sha2_128s>::try_from(sig) else {
        return false;
    };
    vk.try_verify_with_context(msg, ctx, &sig).is_ok()
}
