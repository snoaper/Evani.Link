//! The signed bytes of account proofs and Premium claims (BUILD-PLAN M5 "Formats",
//! SPEC 2.3 and 2.7).
//!
//! The wire structs live in `link-proto` (`AccountProof`, `PremiumClaim`). What is
//! signed is a domain prefix followed by the postcard bytes of every field except the
//! signature, in the wire order:
//!
//! | Statement | Prefix | Then (postcard) |
//! |---|---|---|
//! | Account proof | `evani-link/account-proof/v1` | account, device key (32 bytes), issued, expires, issuer |
//! | Premium claim | `evani-link/premium-claim/v1` | account, plan, issued, expires, issuer |
//!
//! The prefixes keep a proof from ever being read as a claim, or as anything else a
//! key might sign. Times are Unix seconds (UTC). The signature is Ed25519 (64 bytes),
//! checked with `verify_strict`.

use ed25519_dalek::{Signer, SigningKey};
use link_proto::{AccountProof, DeviceKey, PremiumClaim};
use serde::Serialize;

use crate::keys::Issuer;

/// Domain prefix of the account proof's signed bytes.
pub const ACCOUNT_PROOF_DOMAIN: &[u8] = b"evani-link/account-proof/v1";
/// Domain prefix of the Premium claim's signed bytes.
pub const PREMIUM_CLAIM_DOMAIN: &[u8] = b"evani-link/premium-claim/v1";
/// Length of an Ed25519 signature.
pub const SIGNATURE_LEN: usize = 64;
/// Longest account name accepted, in bytes. Keeps a claim at a few hundred bytes
/// (SPEC 2.7).
pub const MAX_ACCOUNT_LEN: usize = 256;
/// Longest plan name accepted, in bytes.
pub const MAX_PLAN_LEN: usize = 64;

/// What is signed in an account proof: every field except the signature.
#[derive(Serialize)]
struct ProofBody<'a> {
    account: &'a str,
    device_key: &'a DeviceKey,
    issued: u64,
    expires: u64,
    issuer: u8,
}

/// What is signed in a Premium claim: every field except the signature.
#[derive(Serialize)]
struct ClaimBody<'a> {
    account: &'a str,
    plan: &'a str,
    issued: u64,
    expires: u64,
    issuer: u8,
}

/// Why a statement could not be made. Only the account service and the preview
/// source make statements, so these mean a bug in the caller, not bad input from a
/// peer (peers' statements are checked by [`crate::Verifier`] instead).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum SignError {
    #[error("The account name is empty or longer than 256 bytes.")]
    BadAccount,
    #[error("The plan name is empty or longer than 64 bytes.")]
    BadPlan,
    #[error("The end time is not after the start time.")]
    BadTimes,
    #[error("The statement could not be written out.")]
    Encode,
    #[error("The statement could not be signed.")]
    Sign,
}

pub(crate) fn account_ok(account: &str) -> bool {
    !account.is_empty() && account.len() <= MAX_ACCOUNT_LEN
}

pub(crate) fn plan_ok(plan: &str) -> bool {
    !plan.is_empty() && plan.len() <= MAX_PLAN_LEN
}

/// The bytes the issuer signs for this account proof (the `signature` field is not
/// part of them).
pub fn account_proof_signed_bytes(proof: &AccountProof) -> Result<Vec<u8>, SignError> {
    let body = ProofBody {
        account: &proof.account,
        device_key: &proof.device_key,
        issued: proof.issued,
        expires: proof.expires,
        issuer: proof.issuer,
    };
    let mut out = Vec::with_capacity(ACCOUNT_PROOF_DOMAIN.len() + 64 + proof.account.len());
    out.extend_from_slice(ACCOUNT_PROOF_DOMAIN);
    postcard::to_extend(&body, out).map_err(|_| SignError::Encode)
}

/// The bytes the issuer signs for this Premium claim (the `signature` field is not
/// part of them).
pub fn premium_claim_signed_bytes(claim: &PremiumClaim) -> Result<Vec<u8>, SignError> {
    let body = ClaimBody {
        account: &claim.account,
        plan: &claim.plan,
        issued: claim.issued,
        expires: claim.expires,
        issuer: claim.issuer,
    };
    let mut out = Vec::with_capacity(
        PREMIUM_CLAIM_DOMAIN.len() + 32 + claim.account.len() + claim.plan.len(),
    );
    out.extend_from_slice(PREMIUM_CLAIM_DOMAIN);
    postcard::to_extend(&body, out).map_err(|_| SignError::Encode)
}

/// Make and sign an account proof: "this device key belongs to this account, until
/// this date" (SPEC 2.3). Used by the preview source and by tests; the real account
/// service makes the same bytes on its side (D8).
pub fn sign_account_proof(
    key: &SigningKey,
    issuer: Issuer,
    account: &str,
    device_key: DeviceKey,
    issued: u64,
    expires: u64,
) -> Result<AccountProof, SignError> {
    if !account_ok(account) {
        return Err(SignError::BadAccount);
    }
    if expires <= issued {
        return Err(SignError::BadTimes);
    }
    let mut proof = AccountProof {
        account: account.to_owned(),
        device_key,
        issued,
        expires,
        issuer: issuer.byte(),
        signature: Vec::new(),
    };
    let bytes = account_proof_signed_bytes(&proof)?;
    let sig = key.try_sign(&bytes).map_err(|_| SignError::Sign)?;
    proof.signature = sig.to_bytes().to_vec();
    Ok(proof)
}

/// Make and sign a Premium claim: "this account has Premium until this time" (SPEC
/// 2.7). It carries nothing else: no job data, no device details, no payment details.
pub fn sign_premium_claim(
    key: &SigningKey,
    issuer: Issuer,
    account: &str,
    plan: &str,
    issued: u64,
    expires: u64,
) -> Result<PremiumClaim, SignError> {
    if !account_ok(account) {
        return Err(SignError::BadAccount);
    }
    if !plan_ok(plan) {
        return Err(SignError::BadPlan);
    }
    if expires <= issued {
        return Err(SignError::BadTimes);
    }
    let mut claim = PremiumClaim {
        account: account.to_owned(),
        plan: plan.to_owned(),
        issued,
        expires,
        issuer: issuer.byte(),
        signature: Vec::new(),
    };
    let bytes = premium_claim_signed_bytes(&claim)?;
    let sig = key.try_sign(&bytes).map_err(|_| SignError::Sign)?;
    claim.signature = sig.to_bytes().to_vec();
    Ok(claim)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn test_key() -> SigningKey {
        SigningKey::from_bytes(&[0x11; 32])
    }

    /// Freezes the account proof format: if these bytes change, every proof already
    /// issued stops verifying. Change only with a new domain prefix (`.../v2`).
    #[test]
    fn account_proof_format_is_frozen() {
        let p = sign_account_proof(
            &test_key(),
            Issuer::AccountService,
            "acct-1",
            [0x22; 32],
            1_000,
            2_000,
        )
        .unwrap();
        let bytes = account_proof_signed_bytes(&p).unwrap();
        assert_eq!(&bytes[..ACCOUNT_PROOF_DOMAIN.len()], ACCOUNT_PROOF_DOMAIN);
        let body = &bytes[ACCOUNT_PROOF_DOMAIN.len()..];
        // account: length 6 then the bytes; key: 32 raw bytes; varint times; issuer.
        let mut want = vec![6u8];
        want.extend_from_slice(b"acct-1");
        want.extend_from_slice(&[0x22; 32]);
        want.extend_from_slice(&[0xe8, 0x07]); // 1000
        want.extend_from_slice(&[0xd0, 0x0f]); // 2000
        want.push(0);
        assert_eq!(body, &want[..]);
        assert_eq!(
            hex(&p.signature),
            GOLDEN_PROOF_SIGNATURE,
            "signature changed"
        );
    }

    /// Freezes the Premium claim format, as above.
    #[test]
    fn premium_claim_format_is_frozen() {
        let c = sign_premium_claim(
            &test_key(),
            Issuer::AccountService,
            "acct-1",
            "premium",
            1_000,
            2_000,
        )
        .unwrap();
        let bytes = premium_claim_signed_bytes(&c).unwrap();
        assert_eq!(&bytes[..PREMIUM_CLAIM_DOMAIN.len()], PREMIUM_CLAIM_DOMAIN);
        let body = &bytes[PREMIUM_CLAIM_DOMAIN.len()..];
        let mut want = vec![6u8];
        want.extend_from_slice(b"acct-1");
        want.push(7);
        want.extend_from_slice(b"premium");
        want.extend_from_slice(&[0xe8, 0x07, 0xd0, 0x0f, 0]);
        assert_eq!(body, &want[..]);
        assert_eq!(
            hex(&c.signature),
            GOLDEN_CLAIM_SIGNATURE,
            "signature changed"
        );
    }

    const GOLDEN_PROOF_SIGNATURE: &str = "f18bea3c90f0673245ab32c2a449503deead915e397f42bdbd83dd3370de82cbb6e6efa8a14a4c7f6884531df142758dc9c95f6c0a394447e683e65ba0d1a601";
    const GOLDEN_CLAIM_SIGNATURE: &str = "81aca6d1e086f347e681db92db9725ffddc5cb1921b8dc6053add909222b407371a29177da86d6552257aa2e92aaf83e01d871b12a06ccd48ce33bde4eea3200";

    #[test]
    fn the_signature_is_not_part_of_the_signed_bytes() {
        let mut p = sign_account_proof(&test_key(), Issuer::Preview, "a", [1; 32], 1, 2).unwrap();
        let before = account_proof_signed_bytes(&p).unwrap();
        p.signature = vec![9; 64];
        assert_eq!(before, account_proof_signed_bytes(&p).unwrap());
    }

    #[test]
    fn a_proof_and_a_claim_never_share_signed_bytes() {
        // Same account, same times, same issuer: the prefixes still keep them apart.
        let p = sign_account_proof(&test_key(), Issuer::Preview, "a", [0; 32], 1, 2).unwrap();
        let c = sign_premium_claim(&test_key(), Issuer::Preview, "a", "p", 1, 2).unwrap();
        assert_ne!(
            account_proof_signed_bytes(&p).unwrap(),
            premium_claim_signed_bytes(&c).unwrap()
        );
        assert_ne!(p.signature, c.signature);
    }

    #[test]
    fn signing_refuses_bad_fields() {
        let k = test_key();
        assert_eq!(
            sign_account_proof(&k, Issuer::Preview, "", [0; 32], 1, 2),
            Err(SignError::BadAccount)
        );
        let long = "x".repeat(MAX_ACCOUNT_LEN + 1);
        assert_eq!(
            sign_account_proof(&k, Issuer::Preview, &long, [0; 32], 1, 2),
            Err(SignError::BadAccount)
        );
        assert_eq!(
            sign_account_proof(&k, Issuer::Preview, "a", [0; 32], 2, 2),
            Err(SignError::BadTimes)
        );
        assert_eq!(
            sign_premium_claim(&k, Issuer::Preview, "a", "", 1, 2),
            Err(SignError::BadPlan)
        );
        let long_plan = "p".repeat(MAX_PLAN_LEN + 1);
        assert_eq!(
            sign_premium_claim(&k, Issuer::Preview, "a", &long_plan, 1, 2),
            Err(SignError::BadPlan)
        );
        assert_eq!(
            sign_premium_claim(&k, Issuer::Preview, "a", "p", 5, 1),
            Err(SignError::BadTimes)
        );
    }

    /// SPEC 2.7: "That is a few hundred bytes."
    #[test]
    fn a_premium_claim_stays_a_few_hundred_bytes() {
        let k = test_key();
        let typical = sign_premium_claim(
            &k,
            Issuer::AccountService,
            "c0ffee00-1234-4abc-8def-0123456789ab",
            "premium",
            1_800_000_000,
            1_800_604_800,
        )
        .unwrap();
        let typical_len = postcard::to_allocvec(&typical).unwrap().len();
        assert!(typical_len < 160, "typical claim is {typical_len} bytes");
        let largest = sign_premium_claim(
            &k,
            Issuer::AccountService,
            &"a".repeat(MAX_ACCOUNT_LEN),
            &"p".repeat(MAX_PLAN_LEN),
            u64::MAX - 1,
            u64::MAX,
        )
        .unwrap();
        let largest_len = postcard::to_allocvec(&largest).unwrap().len();
        assert!(largest_len <= 420, "largest claim is {largest_len} bytes");
    }
}
