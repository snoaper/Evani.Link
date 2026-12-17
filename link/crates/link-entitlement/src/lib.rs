//! Evani.Link's Premium and account-proof interface (BUILD-PLAN M5; SPEC 2.3, 2.4,
//! 2.7, 3.1, 4.1, 4.4, 5.8, 8, 10.8).
//!
//! - [`format`]: the signed bytes of `AccountProof` and `PremiumClaim` (the wire structs
//!   are in `link-proto`): a domain prefix plus postcard, Ed25519.
//! - [`keys`]: the public keys built into the app, by issuer. Issuer 0, the Evani
//!   account service, is a placeholder until D8; issuer 1 is the fixed preview key.
//! - [`Verifier`]: real, offline checks with a [`Refusal`] and a plain sentence for
//!   every failure.
//! - [`AccountService`] and [`PreviewAccountService`]: where statements come from. The
//!   preview source stands in until the account service can sign (D8).
//! - [`OwnPremium`], [`fresher`]: this computer's claim, and fresher claims passed
//!   between peers on the link (never to the introductions server).
//! - [`lapse_plan`], [`message_after_lapse`]: the SPEC 2.7 lapse policy as pure
//!   functions (D10 default: a running job finishes).
//! - [`admission_allowed`]: the hard rule that the account service can never add a
//!   device: only a pinned key with a valid proof is admitted.
//! - [`mode`]: "Preview: Premium not checked" or "Premium", for the status route.
//!
//! This crate depends on `link-proto` only. It has no access to the paired list or the
//! roster, and nothing here writes either (BUILD-PLAN M5 hard rule).

pub mod format;
pub mod keys;
mod lapse;
mod premium;
mod preview;
mod refusal;
mod service;
mod verify;

pub use ed25519_dalek::{SigningKey, VerifyingKey};
pub use format::{
    SignError, account_proof_signed_bytes, premium_claim_signed_bytes, sign_account_proof,
    sign_premium_claim,
};
pub use keys::{Issuer, preview_trusted};
pub use lapse::{
    JobAction, JobDecision, JobPhase, JobView, LapseCause, LapseInput, LapsePlan, LapsePolicy,
    LapseVerdict, LinkPlan, OpenAction, Pairing, RunningOnLapse, lapse_plan, message_after_lapse,
};
pub use premium::{
    CONFIRM_ONLINE, NEEDS_PREMIUM, Offered, OwnPremium, PREMIUM_ENDED, PremiumStatus, can_pair,
    can_turn_on_open, fresher, jobs_allowed,
};
pub use preview::{
    PREVIEW_ACCOUNT, PREVIEW_PLAN, PreviewAccountService, preview_account_proof,
    preview_premium_claim,
};
pub use refusal::Refusal;
pub use service::{AccountService, ClaimRenewal, ServiceError, ServiceFuture, SignedIn};
pub use verify::{HelloCheck, ValidClaim, ValidProof, Verifier};

use link_proto::{AccountProof, DeviceKey, PremiumClaim};

const DAY: u64 = 24 * 60 * 60;

/// How far in the future a statement's issue time may be before it is refused: the
/// clock-skew allowance between computers (BUILD-PLAN M5). Expiry has no grace.
pub const CLOCK_SKEW_SECS: u64 = 5 * 60;
/// Proposed validity of an account proof (SPEC 2.3: 30 days).
pub const PROOF_VALIDITY_SECS: u64 = 30 * DAY;
/// Renew an account proof this long after it was issued (SPEC 2.3: weekly).
pub const PROOF_RENEW_AFTER_SECS: u64 = 7 * DAY;
/// Proposed validity of a Premium claim (SPEC 2.7: 7 days, or the end of the paid
/// period if sooner; the account service decides).
pub const CLAIM_VALIDITY_SECS: u64 = 7 * DAY;
/// Renew a Premium claim this long after it was issued (SPEC 2.7: daily).
pub const CLAIM_RENEW_AFTER_SECS: u64 = DAY;

/// The current time in Unix seconds (UTC). A clock before 1970 reads as 0.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Whether our own account proof is due for renewal (weekly, or already expired).
pub fn proof_renewal_due(proof: &AccountProof, now: u64) -> bool {
    now >= proof.issued.saturating_add(PROOF_RENEW_AFTER_SECS) || now >= proof.expires
}

/// Whether our own Premium claim is due for renewal (daily, or already expired).
pub fn claim_renewal_due(claim: &PremiumClaim, now: u64) -> bool {
    now >= claim.issued.saturating_add(CLAIM_RENEW_AFTER_SECS) || now >= claim.expires
}

/// Which Premium mode this build runs (BUILD-PLAN M5 check 4, D8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Preview statements are trusted, so anyone can make a valid one: Premium is not
    /// really checked. Every debug build, and a release build with feature `preview`.
    Preview,
    /// Only the Evani account service's statements count.
    Premium,
}

impl Mode {
    /// What the status route shows.
    pub fn sentence(self) -> &'static str {
        match self {
            Mode::Preview => "Preview: Premium not checked",
            Mode::Premium => "Premium",
        }
    }

    /// A stable code for the local API.
    pub fn tag(self) -> &'static str {
        match self {
            Mode::Preview => "preview",
            Mode::Premium => "premium",
        }
    }
}

/// The mode this build runs: [`Mode::Preview`] when preview statements are trusted
/// ([`preview_trusted`]), otherwise [`Mode::Premium`].
pub const fn mode() -> Mode {
    if keys::preview_trusted() {
        Mode::Preview
    } else {
        Mode::Premium
    }
}

/// SPEC 2.4 and the BUILD-PLAN M5 hard rule: **the account service can never add a
/// device.** A computer is admitted to a link only when its key is already `pinned`
/// (on the paired list) **and** its account proof is valid. A valid proof for an
/// unpinned key admits nothing; an account proof can only refuse a pinned device.
///
/// The pin check comes first on the wire (SPEC 3.1 step 2: an unknown key is
/// disconnected before anything it sends is read), so in practice `link-core` never
/// even checks a proof for an unpinned key; this function is the rule in one place.
pub fn admission_allowed(pinned: bool, proof: &Result<ValidProof, Refusal>) -> bool {
    pinned && proof.is_ok()
}

/// Compatibility with the spike's `entitlement::premium_ok` (BUILD-PLAN 2.1), for the
/// protocol 1 `diag` commands only. Protocol 1 carries no Premium claim, so this is
/// true only where Premium is not checked ([`Mode::Preview`]) and false in a Premium
/// build: it fails closed. Protocol 2 links use [`Verifier::check_hello`] instead.
///
/// Port: `entitlement::premium_ok(&peer_id)` becomes
/// `link_entitlement::premium_ok(peer_id.as_bytes())`.
pub fn premium_ok(_peer: &DeviceKey) -> bool {
    mode() == Mode::Preview
}

/// The spike's plain words for a computer whose Premium check failed (kept word for
/// word, so the port of the spike's `entitlement.rs` is trivial).
pub const PREMIUM_NEEDED: &str = "Evani.Link needs Evani Premium on the account, and the other computer's could not be \
     confirmed. Nothing was sent.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_sentences_match_the_plan() {
        assert_eq!(Mode::Preview.sentence(), "Preview: Premium not checked");
        assert_eq!(Mode::Premium.sentence(), "Premium");
        assert_eq!(mode() == Mode::Preview, preview_trusted());
    }

    #[test]
    fn premium_needed_is_the_spikes_sentence() {
        assert_eq!(
            PREMIUM_NEEDED,
            "Evani.Link needs Evani Premium on the account, and the other computer's could not be confirmed. Nothing was sent."
        );
    }

    #[test]
    fn renewal_is_due_weekly_for_proofs_and_daily_for_claims() {
        let p = preview_account_proof([1; 32], 1_000).unwrap();
        assert!(!proof_renewal_due(&p, 1_000 + PROOF_RENEW_AFTER_SECS - 1));
        assert!(proof_renewal_due(&p, 1_000 + PROOF_RENEW_AFTER_SECS));
        let c = preview_premium_claim(1_000).unwrap();
        assert!(!claim_renewal_due(&c, 1_000 + CLAIM_RENEW_AFTER_SECS - 1));
        assert!(claim_renewal_due(&c, 1_000 + CLAIM_RENEW_AFTER_SECS));
        assert!(claim_renewal_due(&c, c.expires));
    }

    #[test]
    fn the_clock_reads_after_2025() {
        assert!(unix_now() > 1_735_689_600);
    }
}
