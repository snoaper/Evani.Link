//! This computer's Premium state, fresher claims between peers, and the Premium
//! gates of SPEC 2.7 ("Where it is checked"), 4.1 and 4.4.
//!
//! Claims pass between peers **on the link only** (the `PremiumClaim` message and
//! `Hello`), never to the introductions server (SPEC 2.7, 6.2; BUILD-PLAN M5). Nothing
//! here does any I/O.

use link_proto::{DeclineReason, PremiumClaim};

use crate::refusal::Refusal;
use crate::service::ClaimRenewal;
use crate::verify::{ValidClaim, Verifier};

/// "Evani.Link needs Evani Premium" (SPEC 2.7, "On the laptop itself").
pub const NEEDS_PREMIUM: &str = "Evani.Link needs Evani Premium.";
/// SPEC 2.7, "If Premium cannot be confirmed".
pub const CONFIRM_ONLINE: &str = "Go online once to confirm Premium.";
/// SPEC 2.7, "If Premium lapses", as shown when no job is running.
pub const PREMIUM_ENDED: &str = "Evani Premium has ended. New jobs need Premium.";

/// The Premium state of one computer, as the lapse policy needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PremiumStatus {
    /// A valid, current claim for our account.
    Valid,
    /// No usable claim: not signed in, never had Premium, or the claim was refused
    /// (forged, wrong account, unknown signer). "Evani.Link needs Evani Premium."
    Missing,
    /// A renewal came back without Premium (SPEC 2.7 lapse). Only our own computer
    /// can be in this state; a peer in it shows as `Missing`.
    Ended,
    /// The claim ran out and could not be renewed (SPEC 2.7 "If Premium cannot be
    /// confirmed"). Treated as a lapse until either computer goes online once.
    Unconfirmed,
}

impl PremiumStatus {
    /// The status of a peer from the check of the claim it presented.
    pub fn of_peer(check: &Result<ValidClaim, Refusal>) -> Self {
        match check {
            Ok(_) => PremiumStatus::Valid,
            Err(Refusal::ClaimExpired) => PremiumStatus::Unconfirmed,
            Err(_) => PremiumStatus::Missing,
        }
    }

    pub fn is_valid(self) -> bool {
        self == PremiumStatus::Valid
    }

    /// A stable code for logs and the local API.
    pub fn tag(self) -> &'static str {
        match self {
            PremiumStatus::Valid => "valid",
            PremiumStatus::Missing => "missing",
            PremiumStatus::Ended => "ended",
            PremiumStatus::Unconfirmed => "unconfirmed",
        }
    }

    /// What this computer's own window says, or `None` while Premium is valid
    /// (SPEC 2.7: "Pairing, open to jobs and sending jobs are unavailable. The app
    /// says...").
    pub fn own_sentence(self) -> Option<&'static str> {
        match self {
            PremiumStatus::Valid => None,
            PremiumStatus::Missing => Some(NEEDS_PREMIUM),
            PremiumStatus::Ended => Some(PREMIUM_ENDED),
            PremiumStatus::Unconfirmed => Some(CONFIRM_ONLINE),
        }
    }
}

/// The fresher of two valid claims (SPEC 2.7: "A laptop holding a fresher claim hands
/// it to the other over the link"). Claims that are no longer current at `now` are
/// left out; the later `issued` wins, then the later `expires`; on a tie `a` (the one
/// already held) is kept.
pub fn fresher<'a>(
    a: Option<&'a ValidClaim>,
    b: Option<&'a ValidClaim>,
    now: u64,
) -> Option<&'a ValidClaim> {
    let a = a.filter(|c| c.is_current(now));
    let b = b.filter(|c| c.is_current(now));
    match (a, b) {
        (Some(x), Some(y)) => {
            if (y.issued(), y.expires()) > (x.issued(), x.expires()) {
                Some(y)
            } else {
                Some(x)
            }
        }
        (x, None) => x,
        (None, y) => y,
    }
}

/// What happened to a claim a peer handed us ([`OwnPremium::offered`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offered {
    /// It is fresher than ours: we now hold it (and Premium is valid again if it had
    /// lapsed).
    Adopted,
    /// Valid, but not fresher than the one we hold.
    NotFresher,
    /// Valid, but issued before our own renewal said the account has no Premium.
    FromBeforeEnd,
    /// Not valid for us.
    Refused(Refusal),
}

/// This computer's own Premium claim and lapse state. Pure state: the agent feeds it
/// the account service's answers and the claims peers hand over, and saves
/// [`OwnPremium::claim`] and [`OwnPremium::ended_at`] across restarts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnPremium {
    claim: Option<ValidClaim>,
    ended_at: Option<u64>,
}

impl OwnPremium {
    /// Nothing yet: [`PremiumStatus::Missing`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Restore saved state. A saved claim that no longer checks out (another account,
    /// a signer this build does not trust) is dropped; an expired one is kept, so the
    /// status reads "cannot be confirmed" rather than "needs Premium".
    pub fn restore(
        claim: Option<&PremiumClaim>,
        ended_at: Option<u64>,
        verifier: &Verifier,
        our_account: &str,
        now: u64,
    ) -> Self {
        let claim = claim.and_then(|c| {
            verifier
                .verify_claim_ignoring_expiry(c, our_account, now)
                .ok()
        });
        // A claim issued after the "no Premium" answer means Premium was renewed.
        let ended_at = ended_at.filter(|at| claim.as_ref().is_none_or(|c| c.issued() <= *at));
        OwnPremium { claim, ended_at }
    }

    /// Apply the account service's answer (sign-in or renewal). A claim is checked
    /// first; on refusal nothing changes and the refusal is returned for the log.
    pub fn renewed(
        &mut self,
        renewal: &ClaimRenewal,
        verifier: &Verifier,
        our_account: &str,
        now: u64,
    ) -> Result<(), Refusal> {
        match renewal {
            ClaimRenewal::Premium(c) => {
                let v = verifier.verify_claim(c, our_account, now)?;
                self.claim = Some(v);
                self.ended_at = None;
            }
            ClaimRenewal::NoPremium { at } => {
                self.claim = None;
                self.ended_at = Some(*at);
            }
        }
        Ok(())
    }

    /// A peer handed us its claim (in `Hello` or a `PremiumClaim` message). We keep it
    /// if it is valid for our account and fresher than ours, and, after a lapse, only
    /// if it was issued after the account service said Premium ended.
    pub fn offered(
        &mut self,
        claim: &PremiumClaim,
        verifier: &Verifier,
        our_account: &str,
        now: u64,
    ) -> Offered {
        let v = match verifier.verify_claim(claim, our_account, now) {
            Ok(v) => v,
            Err(r) => return Offered::Refused(r),
        };
        if self.ended_at.is_some_and(|at| v.issued() <= at) {
            return Offered::FromBeforeEnd;
        }
        let current = self.claim.as_ref().filter(|c| c.is_current(now));
        let take = match current {
            None => true,
            Some(c) => (v.issued(), v.expires()) > (c.issued(), c.expires()),
        };
        if take {
            self.claim = Some(v);
            self.ended_at = None;
            Offered::Adopted
        } else {
            Offered::NotFresher
        }
    }

    /// Signed out, or this computer was removed from the account: forget everything.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// This computer's Premium status at `now`.
    pub fn status(&self, now: u64) -> PremiumStatus {
        if self.ended_at.is_some() {
            return PremiumStatus::Ended;
        }
        match &self.claim {
            Some(c) if c.is_current(now) => PremiumStatus::Valid,
            Some(_) => PremiumStatus::Unconfirmed,
            None => PremiumStatus::Missing,
        }
    }

    /// The claim to put in `Hello` or hand to a peer: only while it is valid, so a
    /// lapsed computer presents none and its peers see the lapse too.
    pub fn present(&self, now: u64) -> Option<&PremiumClaim> {
        match self.status(now) {
            PremiumStatus::Valid => self.claim.as_ref().map(ValidClaim::as_claim),
            _ => None,
        }
    }

    /// Whether to hand our claim to a peer whose status is `peer` (SPEC 2.7: the
    /// computer with the fresher claim hands it over).
    pub fn should_hand_over(&self, peer: PremiumStatus, now: u64) -> bool {
        self.status(now).is_valid() && !peer.is_valid()
    }

    /// The claim held (current or not), for saving.
    pub fn claim(&self) -> Option<&ValidClaim> {
        self.claim.as_ref()
    }

    /// When the account service said the account has no Premium, for saving.
    pub fn ended_at(&self) -> Option<u64> {
        self.ended_at
    }
}

/// SPEC 4.1: "The switch cannot be turned on without a valid Premium claim." `Err`
/// carries the sentence to show.
pub fn can_turn_on_open(ours: PremiumStatus) -> Result<(), &'static str> {
    ours.own_sentence().map_or(Ok(()), Err)
}

/// SPEC 2.7 and 4.4: a job may be offered or accepted only while both claims are
/// valid. Otherwise the offer is not sent, or is declined with `not_entitled`.
pub fn jobs_allowed(ours: PremiumStatus, peer: PremiumStatus) -> Result<(), DeclineReason> {
    if ours.is_valid() && peer.is_valid() {
        Ok(())
    } else {
        Err(DeclineReason::NotEntitled)
    }
}

/// SPEC 2.2 step 5 and 2.7: pairing needs a valid claim on both computers. `Err`
/// carries the sentence shown on this computer; `peer` is the other computer's name.
pub fn can_pair(ours: PremiumStatus, peer: PremiumStatus, peer_name: &str) -> Result<(), String> {
    if let Some(s) = ours.own_sentence() {
        return Err(s.to_owned());
    }
    match peer {
        PremiumStatus::Valid => Ok(()),
        PremiumStatus::Unconfirmed => Err(Refusal::ClaimExpired.sentence(peer_name)),
        PremiumStatus::Missing | PremiumStatus::Ended => {
            Err(Refusal::ClaimMissing.sentence(peer_name))
        }
    }
}
