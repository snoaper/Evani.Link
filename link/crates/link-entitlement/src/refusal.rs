//! Why an account proof or a Premium claim was refused, with a plain sentence for
//! each reason (SPEC 2.3, 2.7, 3.1 steps 5 and 7, 8 "Account proof expired..." and the
//! Premium rows).

use link_proto::close_code;

/// Why a statement from another computer (or our own) was not accepted.
///
/// Account-proof refusals close the link (SPEC 3.1 step 5: "Disconnect, tell the user
/// to sign in"); Premium-claim refusals put the link in *Premium needed* (step 7) and
/// never close it on their own.
///
/// The `Display` text is the sentence without a computer name; use
/// [`Refusal::sentence`] to name the other computer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum Refusal {
    // --- Account proof (SPEC 2.3, 2.4 check 3, 3.1 step 5) ---
    /// `Hello` carried no account proof: the other computer is not signed in.
    #[error("Sign in on the other computer to link again.")]
    ProofMissing,
    /// The proof's fields are out of bounds (empty or overlong account, a signature
    /// that is not 64 bytes, an end time before the start time).
    #[error("The other computer's sign-in is damaged. Sign in on it to link again.")]
    ProofMalformed,
    /// The proof names a signer this version does not know (including the account
    /// service before D8 gives this version its key).
    #[error(
        "The other computer's sign-in comes from a service this version of Evani.Link doesn't recognise. Sign in on it to link again."
    )]
    ProofUnknownSigner,
    /// A preview proof, in a build that checks Premium (D8).
    #[error(
        "The other computer uses a preview sign-in, which this version of Evani.Link doesn't accept. Sign in on it with your Evani account to link again."
    )]
    ProofPreviewNotAccepted,
    /// The signature does not match: forged or altered.
    #[error("The other computer's sign-in could not be confirmed. Sign in on it to link again.")]
    ProofBadSignature,
    /// Issued more than five minutes in the future: one of the clocks is wrong.
    #[error(
        "The clocks on this computer and the other computer differ by more than five minutes. Set the date and time on both computers to link again."
    )]
    ProofIssuedInFuture,
    /// The proof ran out (SPEC 8: "Account proof expired, signed out, device removed").
    #[error("The other computer's sign-in has run out. Sign in on it to link again.")]
    ProofExpired,
    /// A valid proof for a different account.
    #[error(
        "The other computer is signed in to a different Evani account. Sign in on it with your account to link again."
    )]
    ProofWrongAccount,
    /// A valid proof for a different device key than the one that authenticated the
    /// connection: someone replayed another computer's proof.
    #[error(
        "The other computer sent a sign-in that belongs to a different computer. Sign in on it to link again."
    )]
    ProofWrongDevice,

    // --- Premium claim (SPEC 2.7, 3.1 step 7) ---
    /// No Premium claim was presented.
    #[error("Evani.Link needs Evani Premium, and the other computer has not confirmed it.")]
    ClaimMissing,
    /// The claim's fields are out of bounds.
    #[error("Evani.Link needs Evani Premium, and the other computer's confirmation is damaged.")]
    ClaimMalformed,
    /// The claim names a signer this version does not know.
    #[error(
        "Evani.Link needs Evani Premium, and the other computer's confirmation comes from a service this version doesn't recognise."
    )]
    ClaimUnknownSigner,
    /// A preview claim, in a build that checks Premium (D8).
    #[error(
        "The other computer runs a preview without Premium, which this version of Evani.Link doesn't accept. Evani.Link needs Evani Premium."
    )]
    ClaimPreviewNotAccepted,
    /// The signature does not match: forged or altered.
    #[error(
        "Evani.Link needs Evani Premium, and the other computer's confirmation could not be checked."
    )]
    ClaimBadSignature,
    /// Issued more than five minutes in the future.
    #[error(
        "The clocks on this computer and the other computer differ by more than five minutes. Set the date and time on both computers to confirm Premium."
    )]
    ClaimIssuedInFuture,
    /// The claim ran out and was not renewed (SPEC 2.7 "If Premium cannot be
    /// confirmed").
    #[error(
        "The other computer's Premium confirmation has run out. Go online once to confirm Premium."
    )]
    ClaimExpired,
    /// A valid claim for a different account.
    #[error(
        "The other computer has Premium on a different Evani account. Evani.Link needs Evani Premium on your account."
    )]
    ClaimWrongAccount,
}

impl Refusal {
    /// Every reason, in a fixed order (for tests and the API documentation).
    pub const ALL: [Refusal; 17] = [
        Refusal::ProofMissing,
        Refusal::ProofMalformed,
        Refusal::ProofUnknownSigner,
        Refusal::ProofPreviewNotAccepted,
        Refusal::ProofBadSignature,
        Refusal::ProofIssuedInFuture,
        Refusal::ProofExpired,
        Refusal::ProofWrongAccount,
        Refusal::ProofWrongDevice,
        Refusal::ClaimMissing,
        Refusal::ClaimMalformed,
        Refusal::ClaimUnknownSigner,
        Refusal::ClaimPreviewNotAccepted,
        Refusal::ClaimBadSignature,
        Refusal::ClaimIssuedInFuture,
        Refusal::ClaimExpired,
        Refusal::ClaimWrongAccount,
    ];

    /// A stable code for logs and the local API.
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::ProofMissing => "proof_missing",
            Refusal::ProofMalformed => "proof_malformed",
            Refusal::ProofUnknownSigner => "proof_unknown_signer",
            Refusal::ProofPreviewNotAccepted => "proof_preview_not_accepted",
            Refusal::ProofBadSignature => "proof_bad_signature",
            Refusal::ProofIssuedInFuture => "proof_issued_in_future",
            Refusal::ProofExpired => "proof_expired",
            Refusal::ProofWrongAccount => "proof_wrong_account",
            Refusal::ProofWrongDevice => "proof_wrong_device",
            Refusal::ClaimMissing => "claim_missing",
            Refusal::ClaimMalformed => "claim_malformed",
            Refusal::ClaimUnknownSigner => "claim_unknown_signer",
            Refusal::ClaimPreviewNotAccepted => "claim_preview_not_accepted",
            Refusal::ClaimBadSignature => "claim_bad_signature",
            Refusal::ClaimIssuedInFuture => "claim_issued_in_future",
            Refusal::ClaimExpired => "claim_expired",
            Refusal::ClaimWrongAccount => "claim_wrong_account",
        }
    }

    /// True for account-proof refusals: the link closes (SPEC 3.1 step 5). False for
    /// Premium-claim refusals: the link goes to *Premium needed* (step 7).
    pub fn is_account_proof(&self) -> bool {
        matches!(
            self,
            Refusal::ProofMissing
                | Refusal::ProofMalformed
                | Refusal::ProofUnknownSigner
                | Refusal::ProofPreviewNotAccepted
                | Refusal::ProofBadSignature
                | Refusal::ProofIssuedInFuture
                | Refusal::ProofExpired
                | Refusal::ProofWrongAccount
                | Refusal::ProofWrongDevice
        )
    }

    /// The QUIC close code to use, if this refusal closes the link:
    /// `close_code::ACCOUNT` for account-proof refusals, `None` for Premium claims.
    pub fn close_code(&self) -> Option<u32> {
        self.is_account_proof().then_some(close_code::ACCOUNT)
    }

    /// The plain sentence for the person at this computer. `peer` is the other
    /// computer's name, for example "Omen 16".
    pub fn sentence(&self, peer: &str) -> String {
        match self {
            Refusal::ProofMissing => format!("Sign in on {peer} to link again."),
            Refusal::ProofMalformed => {
                format!("{peer}'s sign-in is damaged. Sign in on {peer} to link again.")
            }
            Refusal::ProofUnknownSigner => format!(
                "{peer}'s sign-in comes from a service this version of Evani.Link doesn't recognise. Sign in on {peer} to link again."
            ),
            Refusal::ProofPreviewNotAccepted => format!(
                "{peer} uses a preview sign-in, which this version of Evani.Link doesn't accept. Sign in on {peer} with your Evani account to link again."
            ),
            Refusal::ProofBadSignature => {
                format!("{peer}'s sign-in could not be confirmed. Sign in on {peer} to link again.")
            }
            Refusal::ProofIssuedInFuture => format!(
                "The clocks on this computer and {peer} differ by more than five minutes. Set the date and time on both computers to link again."
            ),
            Refusal::ProofExpired => {
                format!("{peer}'s sign-in has run out. Sign in on {peer} to link again.")
            }
            Refusal::ProofWrongAccount => format!(
                "{peer} is signed in to a different Evani account. Sign in on {peer} with your account to link again."
            ),
            Refusal::ProofWrongDevice => format!(
                "{peer} sent a sign-in that belongs to a different computer. Sign in on {peer} to link again."
            ),
            Refusal::ClaimMissing => {
                format!("Evani.Link needs Evani Premium, and {peer} has not confirmed it.")
            }
            Refusal::ClaimMalformed => {
                format!("Evani.Link needs Evani Premium, and {peer}'s confirmation is damaged.")
            }
            Refusal::ClaimUnknownSigner => format!(
                "Evani.Link needs Evani Premium, and {peer}'s confirmation comes from a service this version doesn't recognise."
            ),
            Refusal::ClaimPreviewNotAccepted => format!(
                "{peer} runs a preview without Premium, which this version of Evani.Link doesn't accept. Evani.Link needs Evani Premium."
            ),
            Refusal::ClaimBadSignature => format!(
                "Evani.Link needs Evani Premium, and {peer}'s confirmation could not be checked."
            ),
            Refusal::ClaimIssuedInFuture => format!(
                "The clocks on this computer and {peer} differ by more than five minutes. Set the date and time on both computers to confirm Premium."
            ),
            Refusal::ClaimExpired => format!(
                "{peer}'s Premium confirmation has run out. Go online once to confirm Premium."
            ),
            Refusal::ClaimWrongAccount => format!(
                "{peer} has Premium on a different Evani account. Evani.Link needs Evani Premium on your account."
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Words a person should never have to read in a refusal.
    const JARGON: [&str; 10] = [
        "signature",
        "ed25519",
        "issuer",
        "claim",
        "proof",
        "key",
        "postcard",
        "handshake",
        "token",
        "nonce",
    ];

    #[test]
    fn every_refusal_has_a_unique_code_and_a_plain_sentence() {
        let mut codes = std::collections::HashSet::new();
        for r in Refusal::ALL {
            assert!(codes.insert(r.code()), "{} twice", r.code());
            for s in [r.sentence("Omen 16"), r.to_string()] {
                assert!(s.ends_with('.'), "{s}");
                assert!(s.chars().next().is_some_and(|c| c.is_uppercase()), "{s}");
                let lower = s.to_lowercase();
                for word in JARGON {
                    assert!(!lower.contains(word), "{s:?} contains {word:?}");
                }
            }
            assert!(r.sentence("Omen 16").contains("Omen 16"), "{r:?}");
        }
    }

    #[test]
    fn proof_refusals_close_the_link_and_claim_refusals_do_not() {
        for r in Refusal::ALL {
            if r.code().starts_with("proof_") {
                assert!(r.is_account_proof());
                assert_eq!(r.close_code(), Some(close_code::ACCOUNT));
            } else {
                assert!(!r.is_account_proof());
                assert_eq!(r.close_code(), None);
            }
        }
    }

    /// SPEC 8: "Sign in on Laptop B to link again."
    #[test]
    fn spec_wording_is_kept() {
        assert_eq!(
            Refusal::ProofMissing.sentence("Laptop B"),
            "Sign in on Laptop B to link again."
        );
        assert!(
            Refusal::ProofExpired
                .sentence("Laptop B")
                .ends_with("Sign in on Laptop B to link again.")
        );
        assert!(
            Refusal::ClaimExpired
                .sentence("Laptop B")
                .ends_with("Go online once to confirm Premium.")
        );
        assert!(
            Refusal::ClaimMissing
                .sentence("Laptop B")
                .starts_with("Evani.Link needs Evani Premium")
        );
    }
}
