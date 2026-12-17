//! Where account proofs and Premium claims come from (BUILD-PLAN M5 "The source is
//! stubbed", SPEC 2.3, 2.7).
//!
//! [`AccountService`] is the one interface the agent talks to. Until the Evani
//! account service can sign statements (D8) the agent uses
//! [`crate::PreviewAccountService`]; switching is one constructor in `link-agent`
//! (this crate's README, "Switching to the real account service").
//!
//! **Hard rule (BUILD-PLAN M5): the account service can never add a device.** Nothing
//! here returns or writes a device list: a service hands out statements about *this*
//! computer and the account, and that is all. Admission to a link needs a pinned key
//! first ([`crate::admission_allowed`]).

use std::future::Future;
use std::pin::Pin;

use link_proto::{AccountProof, PremiumClaim};

/// The future every [`AccountService`] call returns. Boxed so the agent can hold any
/// service as `Arc<dyn AccountService>`.
pub type ServiceFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, ServiceError>> + Send + 'a>>;

/// The Evani account service, seen from one computer.
///
/// Every statement it returns must still go through [`crate::Verifier`] (and
/// [`crate::OwnPremium::renewed`] for claims) before it is used or sent to a peer.
pub trait AccountService: Send + Sync {
    /// A short name for logs and the status route ("preview", "evani").
    fn name(&self) -> &'static str;

    /// Sign this computer in: an account proof for this computer's device key, and the
    /// account's Premium state (SPEC 2.3: "When a laptop signs in...").
    fn sign_in(&self) -> ServiceFuture<'_, SignedIn>;

    /// A fresh account proof for this computer's device key. Proposed validity 30
    /// days, renewed weekly while online (SPEC 2.3; [`crate::proof_renewal_due`]).
    fn renew_proof(&self) -> ServiceFuture<'_, AccountProof>;

    /// A fresh Premium claim, or word that the account has no Premium now. Proposed
    /// validity 7 days, renewed daily while online (SPEC 2.7;
    /// [`crate::claim_renewal_due`]).
    fn renew_claim(&self) -> ServiceFuture<'_, ClaimRenewal>;
}

/// The answer to [`AccountService::sign_in`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignedIn {
    /// The account this computer is now signed in to.
    pub account: String,
    /// The proof binding this computer's device key to the account.
    pub proof: AccountProof,
    /// The account's Premium state at sign-in.
    pub premium: ClaimRenewal,
}

/// The answer to a Premium renewal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClaimRenewal {
    /// The account has Premium: here is a fresh claim.
    Premium(PremiumClaim),
    /// The account has no Premium (SPEC 2.7: "a renewal comes back without
    /// Premium"). `at` is the service's time of the answer, in Unix seconds: claims
    /// issued before it no longer count, even if a peer still holds one.
    NoPremium { at: u64 },
}

/// Why the account service could not answer. The `Display` text is the plain
/// sentence for the person at this computer.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServiceError {
    /// No internet, or the service did not answer. Keep what we have and try again
    /// later; a claim that runs out meanwhile becomes "Go online once to confirm
    /// Premium" (SPEC 2.7).
    #[error("Evani.Link can't reach the Evani account service right now. It will try again.")]
    Offline,
    /// The person is not signed in on this computer (or signed out).
    #[error("Sign in to your Evani account on this computer to use Evani.Link.")]
    SignedOut,
    /// This computer was removed from the account (SPEC 2.5, lost or stolen laptop).
    #[error(
        "This computer was removed from your Evani account. Sign in again to use Evani.Link on it."
    )]
    DeviceRemoved,
    /// This build does not allow preview sign-ins (D8): the preview source refuses
    /// to make statements nobody would accept.
    #[error(
        "This version of Evani.Link needs a sign-in with your Evani account. Preview sign-ins are switched off."
    )]
    PreviewNotAllowed,
    /// Anything else. `detail` is for the log only, never shown.
    #[error("The Evani account service had a problem. Evani.Link will try again later.")]
    Failed { detail: String },
}

impl ServiceError {
    /// A stable code for logs and the local API.
    pub fn code(&self) -> &'static str {
        match self {
            ServiceError::Offline => "offline",
            ServiceError::SignedOut => "signed_out",
            ServiceError::DeviceRemoved => "device_removed",
            ServiceError::PreviewNotAllowed => "preview_not_allowed",
            ServiceError::Failed { .. } => "failed",
        }
    }

    /// Whether trying again later can help.
    pub fn is_temporary(&self) -> bool {
        matches!(self, ServiceError::Offline | ServiceError::Failed { .. })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_errors_read_as_plain_sentences() {
        let all = [
            ServiceError::Offline,
            ServiceError::SignedOut,
            ServiceError::DeviceRemoved,
            ServiceError::PreviewNotAllowed,
            ServiceError::Failed {
                detail: "HTTP 503 from https://...".into(),
            },
        ];
        let mut codes = std::collections::HashSet::new();
        for e in all {
            let s = e.to_string();
            assert!(s.ends_with('.'), "{s}");
            assert!(!s.contains("HTTP"), "details stay out of the sentence: {s}");
            assert!(codes.insert(e.code()));
        }
        assert!(ServiceError::Offline.is_temporary());
        assert!(!ServiceError::DeviceRemoved.is_temporary());
    }

    /// The trait can be held as a trait object (one constructor swap in link-agent).
    #[test]
    fn account_service_is_object_safe() {
        fn takes(_: &dyn AccountService) {}
        let s = crate::PreviewAccountService::new([3; 32]);
        takes(&s);
    }
}
