//! Premium entitlement (SPEC 2.7): Evani.Link is for Premium accounts only.
//!
//! STUB. There is no Evani account service yet, so this check always passes.
//! It sits where the spec puts it, so the real check can drop in later:
//! inside pairing once the code is proven (SPEC 2.2 step 5), and in every
//! handshake right after the version check (SPEC 3.1 step 6).

use iroh::EndpointId;

/// Whether the other computer may pair and exchange jobs.
///
/// TODO(SPEC 2.7): check the other computer's signed Premium claim (account,
/// plan, time of issue, expiry, signature) against the account service's key
/// built into the app: valid, not expired, and for the same account as ours.
/// Then refuse in plain words ("Evani.Link needs Evani Premium") when it fails.
/// Until the account service exists this returns `true` for everyone.
pub fn premium_ok(_peer: &EndpointId) -> bool {
    true
}

/// Plain words for a computer whose Premium check failed.
pub const PREMIUM_NEEDED: &str = "Evani.Link needs Evani Premium on the account, and the other computer's could not be \
     confirmed. Nothing was sent.";

#[cfg(test)]
mod tests {
    #[test]
    fn stub_lets_everyone_through_for_now() {
        let key = iroh::SecretKey::from_bytes(&[5u8; 32]).public();
        assert!(super::premium_ok(&key));
    }
}
