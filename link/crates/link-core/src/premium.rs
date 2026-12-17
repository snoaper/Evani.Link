//! The link's account and Premium checks, backed by `link-entitlement` (BUILD-PLAN
//! M2 and M5): SPEC 3.1 step 5 (account proof bound to the key that authenticated
//! the connection, same account) and step 7 (the other side's Premium claim).
//!
//! The pin check comes before any of this on the wire: an unknown key is closed by
//! [`crate::node::Node`] before its `Hello` is read, so a valid proof never admits an
//! unpaired computer (the M5 hard rule, `link_entitlement::admission_allowed`).

use std::sync::{Arc, RwLock};

use link_entitlement::{Verifier, unix_now};
use link_proto::{AccountProof, PremiumClaim};

use crate::handshake::Entitlement;

/// Checks with the keys built into this build, for one account.
pub struct AccountChecks {
    verifier: Verifier,
    account: String,
    /// This computer's own claim, kept fresh by the agent.
    own_claim: Arc<RwLock<Option<PremiumClaim>>>,
    /// Test hook: force "this computer has no Premium".
    force_no_premium: bool,
}

impl std::fmt::Debug for AccountChecks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountChecks")
            .field("account", &self.account)
            .finish()
    }
}

impl AccountChecks {
    /// `account`: this computer's account (from its own proof).
    pub fn new(account: impl Into<String>, own_claim: Arc<RwLock<Option<PremiumClaim>>>) -> Self {
        Self {
            verifier: Verifier::built_in(),
            account: account.into(),
            own_claim,
            force_no_premium: false,
        }
    }

    /// With an explicit verifier (tests).
    pub fn with_verifier(mut self, v: Verifier) -> Self {
        self.verifier = v;
        self
    }

    /// Test hook: behave as if Premium were off on this computer and its peers.
    pub fn force_no_premium(mut self, on: bool) -> Self {
        self.force_no_premium = on;
        self
    }
}

impl Entitlement for AccountChecks {
    fn check_account(
        &self,
        proof: Option<&AccountProof>,
        peer_key: &[u8; 32],
    ) -> Result<(), String> {
        self.verifier
            .verify_proof_opt(proof, &self.account, peer_key, unix_now())
            .map(|_| ())
            .map_err(|r| r.to_string())
    }

    fn check_premium(&self, claim: Option<&PremiumClaim>) -> Result<(), String> {
        if self.force_no_premium {
            return Err(link_entitlement::Refusal::ClaimMissing.to_string());
        }
        self.verifier
            .verify_claim_opt(claim, &self.account, unix_now())
            .map(|_| ())
            .map_err(|r| r.to_string())
    }

    fn own_premium_ok(&self) -> bool {
        if self.force_no_premium {
            return false;
        }
        let own = self.own_claim.read().unwrap_or_else(|p| p.into_inner());
        own.as_ref().is_some_and(|c| {
            self.verifier
                .verify_claim(c, &self.account, unix_now())
                .is_ok()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use link_entitlement::{PREVIEW_ACCOUNT, preview_account_proof, preview_premium_claim};

    fn checks() -> AccountChecks {
        let now = unix_now();
        let own = Arc::new(RwLock::new(Some(preview_premium_claim(now).unwrap())));
        AccountChecks::new(PREVIEW_ACCOUNT, own)
    }

    #[test]
    fn a_preview_proof_for_the_right_key_passes_in_test_builds() {
        let c = checks();
        let key = [4u8; 32];
        let proof = preview_account_proof(key, unix_now()).unwrap();
        assert_eq!(c.check_account(Some(&proof), &key), Ok(()));
        assert!(c.own_premium_ok());
    }

    #[test]
    fn a_proof_for_another_key_is_refused() {
        let c = checks();
        let proof = preview_account_proof([4u8; 32], unix_now()).unwrap();
        assert!(c.check_account(Some(&proof), &[5u8; 32]).is_err());
        assert!(c.check_account(None, &[4u8; 32]).is_err());
    }

    #[test]
    fn forced_off_premium_refuses_claims() {
        let c = checks().force_no_premium(true);
        let claim = preview_premium_claim(unix_now()).unwrap();
        assert!(c.check_premium(Some(&claim)).is_err());
        assert!(!c.own_premium_ok());
    }
}
