//! BLS signatures for finality (`docs/spec/finality.md` §1, owner decision
//! B1): BLS12-381 with public keys in G1 (48 bytes) and signatures in G2
//! (96 bytes), the IETF proof-of-possession scheme, through `blst`. No
//! pairing, hash-to-curve or subgroup code of our own: this module only
//! fixes the domains and the checks the spec requires.
//!
//! - Every public key passes KeyValidate (on the curve, in the subgroup, not
//!   the identity) before it is used.
//! - Every signature is checked for subgroup membership.
//! - Aggregates are checked with FastAggregateVerify over one message, and
//!   only over keys whose possession is proven (by a stake's deposit
//!   signature, or an inline proof, §8): without that, a "rogue key" built
//!   from a victim's key would forge a vote the victim never cast.

use blst::min_pk::{AggregatePublicKey, PublicKey, Signature};
use blst::BLST_ERROR;
use keystead_common::Hash256;

/// The signature ciphersuite (IETF `draft-irtf-cfrg-bls-signature`,
/// proof-of-possession scheme, signatures in G2).
pub const DST_SIGNATURE: &[u8] = b"BLS_SIG_BLS12381G2_XMD:SHA-256_SSWU_RO_POP_";
/// The proof-of-possession ciphersuite: its own tag, so a proof can never
/// pass as a vote or the other way round.
pub const DST_POP: &[u8] = b"BLS_POP_BLS12381G2_XMD:SHA-256_SSWU_RO_POP_";

/// A finality public key, compressed G1.
pub type FfgKey = [u8; 48];
/// A BLS signature, compressed G2.
pub type FfgSig = [u8; 96];

/// `Tagged("KSTD/ffg/" + kind, magic | genesis_hash | fork_version | data)`
/// (§1): every signed finality message carries the network, its genesis and
/// the fork, so nothing signed for one replays on another.
pub fn signing_root(
    kind: &str,
    magic: [u8; 4],
    genesis_hash: &Hash256,
    fork_version: u32,
    data: &[u8],
) -> Hash256 {
    let mut buf = Vec::with_capacity(4 + 32 + 4 + data.len());
    buf.extend_from_slice(&magic);
    buf.extend_from_slice(genesis_hash.as_bytes());
    buf.extend_from_slice(&fork_version.to_le_bytes());
    buf.extend_from_slice(data);
    Hash256::tagged(&format!("KSTD/ffg/{kind}"), &buf)
}

/// KeyValidate: a well-formed point, in the subgroup, not the identity.
pub fn key_validate(key: &FfgKey) -> bool {
    PublicKey::key_validate(key).is_ok()
}

fn public_key(key: &FfgKey) -> Option<PublicKey> {
    PublicKey::key_validate(key).ok()
}

/// A signature that decodes and is in the subgroup (the identity refused).
fn signature(sig: &FfgSig) -> Option<Signature> {
    Signature::sig_validate(sig, true).ok()
}

/// `key`'s signature `sig` over `root`.
pub fn verify(key: &FfgKey, root: &Hash256, sig: &FfgSig) -> bool {
    let (Some(key), Some(sig)) = (public_key(key), signature(sig)) else {
        return false;
    };
    sig.verify(false, root.as_bytes(), DST_SIGNATURE, &[], &key, false) == BLST_ERROR::BLST_SUCCESS
}

/// FastAggregateVerify: `sig` is the aggregate of every one of `keys`
/// signing `root`. The caller must have checked each key's possession
/// (§8); each is KeyValidated here. No keys verifies nothing.
pub fn fast_aggregate_verify(keys: &[FfgKey], root: &Hash256, sig: &FfgSig) -> bool {
    if keys.is_empty() {
        return false;
    }
    let Some(sig) = signature(sig) else {
        return false;
    };
    let Some(points) = keys
        .iter()
        .map(public_key)
        .collect::<Option<Vec<PublicKey>>>()
    else {
        return false;
    };
    let refs: Vec<&PublicKey> = points.iter().collect();
    let Ok(aggregate) = AggregatePublicKey::aggregate(&refs, false) else {
        return false;
    };
    sig.fast_aggregate_verify_pre_aggregated(
        false,
        root.as_bytes(),
        DST_SIGNATURE,
        &aggregate.to_public_key(),
    ) == BLST_ERROR::BLST_SUCCESS
}

/// PopVerify: `pop` proves possession of `key` (the key's own signature
/// over its encoding, under [`DST_POP`]).
pub fn pop_verify(key: &FfgKey, pop: &FfgSig) -> bool {
    let (Some(point), Some(sig)) = (public_key(key), signature(pop)) else {
        return false;
    };
    sig.verify(false, key, DST_POP, &[], &point, false) == BLST_ERROR::BLST_SUCCESS
}

/// Signing, for tests and for the wallet (`keystead-wallet-core` holds the
/// keys; consensus only verifies).
pub mod sign {
    use super::{FfgKey, FfgSig, DST_POP, DST_SIGNATURE};
    /// `blst`'s secret key, so callers needn't depend on `blst` to name it.
    pub use blst::min_pk::SecretKey;
    use keystead_common::Hash256;

    /// The public key of `secret`.
    pub fn public(secret: &SecretKey) -> FfgKey {
        secret.sk_to_pk().compress()
    }

    /// `secret`'s signature over `root`.
    pub fn sign(secret: &SecretKey, root: &Hash256) -> FfgSig {
        secret.sign(root.as_bytes(), DST_SIGNATURE, &[]).compress()
    }

    /// `secret`'s proof of possession of its public key.
    pub fn pop(secret: &SecretKey) -> FfgSig {
        secret.sign(&public(secret), DST_POP, &[]).compress()
    }

    /// A finality secret key from `ikm` (at least 32 bytes), for tests and
    /// tools; the wallet derives its keys by EIP-2333.
    pub fn key_from(ikm: &[u8]) -> Option<SecretKey> {
        SecretKey::key_gen(ikm, &[]).ok()
    }

    /// A Stake output kind with a finality key made from `seed` and a valid
    /// deposit signature, for tests that build stakes by hand. Test-only:
    /// the key comes from one byte.
    #[cfg(any(test, feature = "test-util"))]
    pub fn stake_kind(
        params: &crate::Params,
        seed: u8,
        lock: &crate::tx::LockHash,
        vote_key: [u8; 33],
        reward_lock: crate::tx::LockHash,
        amount: keystead_common::Amount,
    ) -> crate::tx::OutputKind {
        // 32 bytes of key material: always enough for key_gen.
        let secret = SecretKey::key_gen(&[seed; 32], &[]).expect("32 bytes of key material");
        let ffg_key = public(&secret);
        let data = crate::tx::deposit_data(&ffg_key, lock, &reward_lock, amount);
        crate::tx::OutputKind::Stake {
            vote_key,
            reward_lock,
            ffg_key,
            deposit_sig: sign(&secret, &params.ffg_root("deposit", &data)),
        }
    }

    /// An aggregate of `sigs` (each already a valid signature).
    pub fn aggregate(sigs: &[FfgSig]) -> Option<FfgSig> {
        let parsed: Vec<blst::min_pk::Signature> = sigs
            .iter()
            .map(|s| blst::min_pk::Signature::from_bytes(s).ok())
            .collect::<Option<_>>()?;
        let refs: Vec<&blst::min_pk::Signature> = parsed.iter().collect();
        blst::min_pk::AggregateSignature::aggregate(&refs, true)
            .ok()
            .map(|a| a.to_signature().compress())
    }
}

#[cfg(test)]
mod tests {
    use super::sign::{aggregate, pop, public, sign};
    use super::*;
    use blst::min_pk::SecretKey;

    fn secret(n: u8) -> SecretKey {
        SecretKey::key_gen(&[n; 32], &[]).unwrap()
    }

    fn root(n: u8) -> Hash256 {
        signing_root("vote", *b"KSTR", &Hash256([1; 32]), 1, &[n])
    }

    #[test]
    fn a_signature_verifies_only_for_its_key_message_and_domain() {
        let (a, b) = (secret(1), secret(2));
        let sig = sign(&a, &root(1));
        assert!(verify(&public(&a), &root(1), &sig));
        assert!(!verify(&public(&b), &root(1), &sig));
        assert!(!verify(&public(&a), &root(2), &sig));
        // Another network, genesis or fork gives another root.
        assert_ne!(
            root(1),
            signing_root("vote", *b"KSTD", &Hash256([1; 32]), 1, &[1])
        );
        assert_ne!(
            root(1),
            signing_root("vote", *b"KSTR", &Hash256([2; 32]), 1, &[1])
        );
        assert_ne!(
            root(1),
            signing_root("vote", *b"KSTR", &Hash256([1; 32]), 2, &[1])
        );
        assert_ne!(
            root(1),
            signing_root("deposit", *b"KSTR", &Hash256([1; 32]), 1, &[1])
        );
        // A proof of possession is not a vote, nor the other way round.
        let proof = pop(&a);
        assert!(pop_verify(&public(&a), &proof));
        assert!(!pop_verify(&public(&b), &proof));
        assert!(!verify(&public(&a), &root(1), &proof));
        assert!(!pop_verify(&public(&a), &sig));
    }

    #[test]
    fn junk_keys_and_signatures_are_refused() {
        assert!(!key_validate(&[0; 48]));
        assert!(!key_validate(&[0xff; 48]));
        // The identity (compressed infinity) is refused as a key.
        let mut infinity = [0u8; 48];
        infinity[0] = 0xc0;
        assert!(!key_validate(&infinity));
        let a = secret(3);
        assert!(key_validate(&public(&a)));
        assert!(!verify(&public(&a), &root(1), &[0; 96]));
        let mut sig_infinity = [0u8; 96];
        sig_infinity[0] = 0xc0;
        assert!(!verify(&public(&a), &root(1), &sig_infinity));
    }

    #[test]
    fn an_aggregate_verifies_only_for_exactly_its_signers() {
        let keys: Vec<SecretKey> = (1..=4).map(secret).collect();
        let message = root(7);
        let sigs: Vec<FfgSig> = keys[..3].iter().map(|k| sign(k, &message)).collect();
        let agg = aggregate(&sigs).unwrap();
        let signers: Vec<FfgKey> = keys[..3].iter().map(public).collect();
        assert!(fast_aggregate_verify(&signers, &message, &agg));
        // One signer missing or one extra: refused.
        assert!(!fast_aggregate_verify(&signers[..2], &message, &agg));
        let mut extra = signers.clone();
        extra.push(public(&keys[3]));
        assert!(!fast_aggregate_verify(&extra, &message, &agg));
        assert!(!fast_aggregate_verify(&signers, &root(8), &agg));
        assert!(!fast_aggregate_verify(&[], &message, &agg));
    }

    /// Why possession must be proven before aggregating (review C1): a key
    /// built from a victim's makes the pair "sign" what only the attacker
    /// signed. The aggregate check alone can't tell; a proof of possession
    /// for the rogue key is impossible to make.
    #[test]
    fn a_rogue_key_passes_the_aggregate_check_but_has_no_proof_of_possession() {
        use blst::min_pk::AggregatePublicKey;
        let victim = public(&secret(5));
        let attacker = secret(6);
        // rogue = attacker − victim, so victim + rogue = attacker's key.
        let neg = {
            // Negating a compressed G1 point flips its sign bit.
            let mut bytes = victim;
            bytes[0] ^= 0x20;
            PublicKey::from_bytes(&bytes).unwrap()
        };
        let attacker_pk = attacker.sk_to_pk();
        let rogue = AggregatePublicKey::aggregate(&[&attacker_pk, &neg], false)
            .unwrap()
            .to_public_key()
            .compress();
        let message = root(9);
        let forged = sign(&attacker, &message);
        assert!(fast_aggregate_verify(&[victim, rogue], &message, &forged));
        // Nobody holds the rogue key's secret, so no proof exists; the
        // attacker's own proof doesn't fit it.
        assert!(!pop_verify(&rogue, &pop(&attacker)));
    }
}
