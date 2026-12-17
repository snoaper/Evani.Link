//! The preview source (BUILD-PLAN M5, D8): until the Evani account service can sign
//! statements, the agent makes its own account proof (for its own device key) and
//! its own Premium claim (plan `"preview"`), signed with the fixed preview key.
//!
//! The preview account name is the same fixed string on every preview computer, so
//! two preview computers count as the same account and can pair and link. Only builds
//! that trust preview accept these statements ([`crate::keys::preview_trusted`]); the
//! status route then says "Preview: Premium not checked" ([`crate::mode`]).

use std::future::ready;

use link_proto::{AccountProof, DeviceKey, PremiumClaim};

use crate::format::{SignError, sign_account_proof, sign_premium_claim};
use crate::keys::{self, Issuer};
use crate::service::{AccountService, ClaimRenewal, ServiceError, ServiceFuture, SignedIn};
use crate::{CLAIM_VALIDITY_SECS, PROOF_VALIDITY_SECS};

/// The account every preview computer is signed in to.
pub const PREVIEW_ACCOUNT: &str = "evani-link-preview";

/// The plan named in preview Premium claims.
pub const PREVIEW_PLAN: &str = "preview";

/// A preview account proof for `device_key`, valid from `now` for
/// [`PROOF_VALIDITY_SECS`]. Made in every build; only builds that trust preview
/// accept it.
pub fn preview_account_proof(device_key: DeviceKey, now: u64) -> Result<AccountProof, SignError> {
    sign_account_proof(
        &keys::preview_signing_key(),
        Issuer::Preview,
        PREVIEW_ACCOUNT,
        device_key,
        now,
        now.saturating_add(PROOF_VALIDITY_SECS),
    )
}

/// A preview Premium claim, valid from `now` for [`CLAIM_VALIDITY_SECS`].
pub fn preview_premium_claim(now: u64) -> Result<PremiumClaim, SignError> {
    sign_premium_claim(
        &keys::preview_signing_key(),
        Issuer::Preview,
        PREVIEW_ACCOUNT,
        PREVIEW_PLAN,
        now,
        now.saturating_add(CLAIM_VALIDITY_SECS),
    )
}

/// The stub account service: signs this computer in to the preview account and
/// always has Premium. In a build that does not trust preview it refuses with
/// [`ServiceError::PreviewNotAllowed`] instead of making statements nobody accepts.
#[derive(Debug, Clone)]
pub struct PreviewAccountService {
    device_key: DeviceKey,
    clock: fn() -> u64,
}

impl PreviewAccountService {
    /// The preview service for this computer's device key (its Iroh endpoint ID).
    pub fn new(device_key: DeviceKey) -> Self {
        Self::with_clock(device_key, crate::unix_now)
    }

    /// The same, with a clock (Unix seconds), for tests.
    pub fn with_clock(device_key: DeviceKey, clock: fn() -> u64) -> Self {
        PreviewAccountService { device_key, clock }
    }

    /// The device key the proofs are made for.
    pub fn device_key(&self) -> &DeviceKey {
        &self.device_key
    }

    fn allowed() -> Result<(), ServiceError> {
        if keys::preview_trusted() {
            Ok(())
        } else {
            Err(ServiceError::PreviewNotAllowed)
        }
    }

    fn proof_now(&self) -> Result<AccountProof, ServiceError> {
        Self::allowed()?;
        preview_account_proof(self.device_key, (self.clock)()).map_err(failed)
    }

    fn claim_now(&self) -> Result<ClaimRenewal, ServiceError> {
        Self::allowed()?;
        preview_premium_claim((self.clock)())
            .map(ClaimRenewal::Premium)
            .map_err(failed)
    }
}

fn failed(e: SignError) -> ServiceError {
    ServiceError::Failed {
        detail: format!("preview statement: {e}"),
    }
}

impl AccountService for PreviewAccountService {
    fn name(&self) -> &'static str {
        "preview"
    }

    fn sign_in(&self) -> ServiceFuture<'_, SignedIn> {
        let r = self.proof_now().and_then(|proof| {
            Ok(SignedIn {
                account: PREVIEW_ACCOUNT.to_owned(),
                proof,
                premium: self.claim_now()?,
            })
        });
        Box::pin(ready(r))
    }

    fn renew_proof(&self) -> ServiceFuture<'_, AccountProof> {
        Box::pin(ready(self.proof_now()))
    }

    fn renew_claim(&self) -> ServiceFuture<'_, ClaimRenewal> {
        Box::pin(ready(self.claim_now()))
    }
}

#[cfg(test)]
mod tests {
    use std::task::{Context, Poll, Waker};

    use super::*;
    use crate::Verifier;

    /// The preview service never waits, so one poll finishes it.
    fn now_or_never<T>(mut f: ServiceFuture<'_, T>) -> Result<T, ServiceError> {
        let mut cx = Context::from_waker(Waker::noop());
        match f.as_mut().poll(&mut cx) {
            Poll::Ready(r) => r,
            Poll::Pending => panic!("the preview service should answer at once"),
        }
    }

    fn fixed_clock() -> u64 {
        1_800_000_000
    }

    #[test]
    fn preview_statements_are_for_the_fixed_account_and_this_device() {
        let p = preview_account_proof([4; 32], 100).unwrap();
        assert_eq!(p.account, PREVIEW_ACCOUNT);
        assert_eq!(p.device_key, [4; 32]);
        assert_eq!(p.issuer, Issuer::Preview.byte());
        assert_eq!(p.expires - p.issued, PROOF_VALIDITY_SECS);
        let c = preview_premium_claim(100).unwrap();
        assert_eq!(c.account, PREVIEW_ACCOUNT);
        assert_eq!(c.plan, PREVIEW_PLAN);
        assert_eq!(c.expires - c.issued, CLAIM_VALIDITY_SECS);
    }

    /// Two preview computers count as the same account: each accepts the other's
    /// proof (bound to the other's own key) and claim.
    #[test]
    fn two_preview_computers_are_the_same_account() {
        let v = Verifier::with_keys(None, true);
        let now = fixed_clock();
        let a = PreviewAccountService::with_clock([0xa; 32], fixed_clock);
        let b = PreviewAccountService::with_clock([0xb; 32], fixed_clock);
        if !keys::preview_trusted() {
            assert_eq!(
                now_or_never(a.sign_in()).unwrap_err(),
                ServiceError::PreviewNotAllowed
            );
            return;
        }
        let sa = now_or_never(a.sign_in()).unwrap();
        let sb = now_or_never(b.sign_in()).unwrap();
        assert_eq!(sa.account, sb.account);
        // B checks A's proof against the key A authenticated with, and the reverse.
        let pa = v
            .verify_proof(&sa.proof, &sb.account, &[0xa; 32], now)
            .unwrap();
        let pb = v
            .verify_proof(&sb.proof, &sa.account, &[0xb; 32], now)
            .unwrap();
        assert_eq!(pa.issuer(), Issuer::Preview);
        assert_eq!(pb.account(), PREVIEW_ACCOUNT);
        // A's proof replayed by B is refused: it is bound to A's key.
        assert_eq!(
            v.verify_proof(&sa.proof, PREVIEW_ACCOUNT, &[0xb; 32], now),
            Err(crate::Refusal::ProofWrongDevice)
        );
        let ClaimRenewal::Premium(claim) = sa.premium else {
            panic!("preview always has Premium");
        };
        v.verify_claim(&claim, PREVIEW_ACCOUNT, now).unwrap();
    }

    #[test]
    fn renewals_use_the_clock() {
        if !keys::preview_trusted() {
            return;
        }
        let s = PreviewAccountService::with_clock([1; 32], fixed_clock);
        assert_eq!(now_or_never(s.renew_proof()).unwrap().issued, fixed_clock());
        match now_or_never(s.renew_claim()).unwrap() {
            ClaimRenewal::Premium(c) => assert_eq!(c.issued, fixed_clock()),
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(s.name(), "preview");
        assert_eq!(s.device_key(), &[1; 32]);
    }
}
