//! Checking account proofs and Premium claims: fully real and offline, against the
//! public keys built into the app (SPEC 2.3, 2.4 check 3, 2.7, 3.1 steps 5 and 7;
//! BUILD-PLAN M5 "Verification").
//!
//! Order of the checks, the same for both statements:
//! 1. shape (account and plan length, a 64-byte signature, end after start);
//! 2. the signer is one this build trusts (D8);
//! 3. the Ed25519 signature (`verify_strict`);
//! 4. not issued more than [`CLOCK_SKEW_SECS`](crate::CLOCK_SKEW_SECS) in the future;
//! 5. not expired (`now >= expires` is expired; no grace);
//! 6. the account is ours;
//! 7. proofs only: the device key is the key that authenticated the connection.
//!
//! The signature is checked before anything the statement says is believed, so a
//! forged statement is always reported as "could not be confirmed", never as
//! "wrong account".

use ed25519_dalek::{Signature, VerifyingKey};
use link_proto::{AccountProof, DeviceKey, Hello, PremiumClaim};

use crate::CLOCK_SKEW_SECS;
use crate::format::{
    SIGNATURE_LEN, account_ok, account_proof_signed_bytes, plan_ok, premium_claim_signed_bytes,
};
use crate::keys::{self, Issuer};
use crate::refusal::Refusal;

/// Checks statements against a fixed set of trusted keys.
///
/// The agent uses [`Verifier::built_in`]. [`Verifier::with_keys`] exists for tests and
/// for trying a new account-service key before it is built in.
#[derive(Debug, Clone)]
pub struct Verifier {
    account_service: Option<VerifyingKey>,
    preview: Option<VerifyingKey>,
}

/// Which statement is being checked, to pick the right refusal.
#[derive(Clone, Copy)]
enum Kind {
    Proof,
    Claim,
}

impl Kind {
    fn malformed(self) -> Refusal {
        match self {
            Kind::Proof => Refusal::ProofMalformed,
            Kind::Claim => Refusal::ClaimMalformed,
        }
    }
    fn unknown(self) -> Refusal {
        match self {
            Kind::Proof => Refusal::ProofUnknownSigner,
            Kind::Claim => Refusal::ClaimUnknownSigner,
        }
    }
    fn preview_refused(self) -> Refusal {
        match self {
            Kind::Proof => Refusal::ProofPreviewNotAccepted,
            Kind::Claim => Refusal::ClaimPreviewNotAccepted,
        }
    }
    fn bad_signature(self) -> Refusal {
        match self {
            Kind::Proof => Refusal::ProofBadSignature,
            Kind::Claim => Refusal::ClaimBadSignature,
        }
    }
    fn future(self) -> Refusal {
        match self {
            Kind::Proof => Refusal::ProofIssuedInFuture,
            Kind::Claim => Refusal::ClaimIssuedInFuture,
        }
    }
    fn expired(self) -> Refusal {
        match self {
            Kind::Proof => Refusal::ProofExpired,
            Kind::Claim => Refusal::ClaimExpired,
        }
    }
    fn wrong_account(self) -> Refusal {
        match self {
            Kind::Proof => Refusal::ProofWrongAccount,
            Kind::Claim => Refusal::ClaimWrongAccount,
        }
    }
}

/// The fields every statement shares.
struct Common<'a> {
    account: &'a str,
    issued: u64,
    expires: u64,
    issuer: u8,
    signature: &'a [u8],
}

impl Verifier {
    /// The keys built into this app, with this build's preview rule (D8): the account
    /// service's key once it exists, and the preview key only in builds that allow
    /// preview ([`keys::preview_trusted`]).
    pub fn built_in() -> Self {
        Verifier {
            account_service: keys::account_service_key(),
            preview: keys::preview_trusted().then(keys::preview_key),
        }
    }

    /// A verifier with explicit keys. `trust_preview` decides whether preview
    /// statements are accepted. For tests, and for trying a new account-service key
    /// before it is built in; the agent itself uses [`Verifier::built_in`].
    pub fn with_keys(account_service: Option<VerifyingKey>, trust_preview: bool) -> Self {
        Verifier {
            account_service,
            preview: trust_preview.then(keys::preview_key),
        }
    }

    /// Whether this verifier accepts preview statements.
    pub fn trusts_preview(&self) -> bool {
        self.preview.is_some()
    }

    fn key_for(&self, issuer: u8, kind: Kind) -> Result<(Issuer, &VerifyingKey), Refusal> {
        match Issuer::from_byte(issuer) {
            Some(Issuer::AccountService) => self
                .account_service
                .as_ref()
                .map(|k| (Issuer::AccountService, k))
                .ok_or(kind.unknown()),
            Some(Issuer::Preview) => self
                .preview
                .as_ref()
                .map(|k| (Issuer::Preview, k))
                .ok_or(kind.preview_refused()),
            None => Err(kind.unknown()),
        }
    }

    /// Steps 1 to 6 of the module docs. `check_expiry` is false only when restoring
    /// a saved claim, whose expiry decides "valid" or "cannot be confirmed" later.
    fn check_common(
        &self,
        kind: Kind,
        c: &Common<'_>,
        signed: Result<Vec<u8>, crate::SignError>,
        our_account: &str,
        now: u64,
        check_expiry: bool,
    ) -> Result<Issuer, Refusal> {
        if !account_ok(c.account) || c.signature.len() != SIGNATURE_LEN || c.expires <= c.issued {
            return Err(kind.malformed());
        }
        let (issuer, key) = self.key_for(c.issuer, kind)?;
        let bytes = signed.map_err(|_| kind.malformed())?;
        let sig = Signature::from_slice(c.signature).map_err(|_| kind.malformed())?;
        key.verify_strict(&bytes, &sig)
            .map_err(|_| kind.bad_signature())?;
        if c.issued > now.saturating_add(CLOCK_SKEW_SECS) {
            return Err(kind.future());
        }
        if check_expiry && now >= c.expires {
            return Err(kind.expired());
        }
        if c.account != our_account {
            return Err(kind.wrong_account());
        }
        Ok(issuer)
    }

    /// Check an account proof (SPEC 2.3): signed by a trusted key, not expired, not
    /// issued in the future beyond the skew, for `our_account`, and bound to
    /// `authenticated_key`, the device key that just authenticated the connection.
    pub fn verify_proof(
        &self,
        proof: &AccountProof,
        our_account: &str,
        authenticated_key: &DeviceKey,
        now: u64,
    ) -> Result<ValidProof, Refusal> {
        let common = Common {
            account: &proof.account,
            issued: proof.issued,
            expires: proof.expires,
            issuer: proof.issuer,
            signature: &proof.signature,
        };
        let signed = account_proof_signed_bytes(proof);
        let issuer = self.check_common(Kind::Proof, &common, signed, our_account, now, true)?;
        if proof.device_key != *authenticated_key {
            return Err(Refusal::ProofWrongDevice);
        }
        Ok(ValidProof {
            proof: proof.clone(),
            issuer,
        })
    }

    /// [`Verifier::verify_proof`] for the optional proof of a `Hello`: `None` is
    /// refused as [`Refusal::ProofMissing`].
    pub fn verify_proof_opt(
        &self,
        proof: Option<&AccountProof>,
        our_account: &str,
        authenticated_key: &DeviceKey,
        now: u64,
    ) -> Result<ValidProof, Refusal> {
        let proof = proof.ok_or(Refusal::ProofMissing)?;
        self.verify_proof(proof, our_account, authenticated_key, now)
    }

    /// Check a Premium claim (SPEC 2.7): signed by a trusted key, not expired, not
    /// issued in the future beyond the skew, and for `our_account`.
    pub fn verify_claim(
        &self,
        claim: &PremiumClaim,
        our_account: &str,
        now: u64,
    ) -> Result<ValidClaim, Refusal> {
        self.verify_claim_inner(claim, our_account, now, true)
    }

    /// [`Verifier::verify_claim`] for the optional claim of a `Hello`: `None` is
    /// refused as [`Refusal::ClaimMissing`].
    pub fn verify_claim_opt(
        &self,
        claim: Option<&PremiumClaim>,
        our_account: &str,
        now: u64,
    ) -> Result<ValidClaim, Refusal> {
        let claim = claim.ok_or(Refusal::ClaimMissing)?;
        self.verify_claim(claim, our_account, now)
    }

    /// Every check except expiry: for a saved claim, whose expiry then decides
    /// between "valid" and "cannot be confirmed".
    pub(crate) fn verify_claim_ignoring_expiry(
        &self,
        claim: &PremiumClaim,
        our_account: &str,
        now: u64,
    ) -> Result<ValidClaim, Refusal> {
        self.verify_claim_inner(claim, our_account, now, false)
    }

    fn verify_claim_inner(
        &self,
        claim: &PremiumClaim,
        our_account: &str,
        now: u64,
        check_expiry: bool,
    ) -> Result<ValidClaim, Refusal> {
        if !plan_ok(&claim.plan) {
            return Err(Refusal::ClaimMalformed);
        }
        let common = Common {
            account: &claim.account,
            issued: claim.issued,
            expires: claim.expires,
            issuer: claim.issuer,
            signature: &claim.signature,
        };
        let signed = premium_claim_signed_bytes(claim);
        let issuer =
            self.check_common(Kind::Claim, &common, signed, our_account, now, check_expiry)?;
        Ok(ValidClaim {
            claim: claim.clone(),
            issuer,
        })
    }

    /// SPEC 3.1 steps 5 and 7 for a received `Hello`: the account proof (bound to the
    /// key that authenticated the connection) and the Premium claim.
    pub fn check_hello(
        &self,
        hello: &Hello,
        our_account: &str,
        authenticated_key: &DeviceKey,
        now: u64,
    ) -> HelloCheck {
        HelloCheck {
            proof: self.verify_proof_opt(
                hello.account_proof.as_ref(),
                our_account,
                authenticated_key,
                now,
            ),
            claim: self.verify_claim_opt(hello.premium_claim.as_ref(), our_account, now),
        }
    }
}

/// An account proof that passed every check of [`Verifier::verify_proof`]. Only the
/// verifier makes these, so holding one shows the proof was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidProof {
    proof: AccountProof,
    issuer: Issuer,
}

impl ValidProof {
    pub fn account(&self) -> &str {
        &self.proof.account
    }
    pub fn device_key(&self) -> &DeviceKey {
        &self.proof.device_key
    }
    pub fn issued(&self) -> u64 {
        self.proof.issued
    }
    pub fn expires(&self) -> u64 {
        self.proof.expires
    }
    pub fn issuer(&self) -> Issuer {
        self.issuer
    }
    /// Still valid at `now` (it was when it was checked).
    pub fn is_current(&self, now: u64) -> bool {
        now < self.proof.expires
    }
    pub fn as_proof(&self) -> &AccountProof {
        &self.proof
    }
    pub fn into_proof(self) -> AccountProof {
        self.proof
    }
}

/// A Premium claim that passed the checks of [`Verifier::verify_claim`]. Only the
/// verifier makes these. A claim can expire after it was checked: use
/// [`ValidClaim::is_current`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidClaim {
    claim: PremiumClaim,
    issuer: Issuer,
}

impl ValidClaim {
    pub fn account(&self) -> &str {
        &self.claim.account
    }
    pub fn plan(&self) -> &str {
        &self.claim.plan
    }
    pub fn issued(&self) -> u64 {
        self.claim.issued
    }
    pub fn expires(&self) -> u64 {
        self.claim.expires
    }
    pub fn issuer(&self) -> Issuer {
        self.issuer
    }
    /// Still valid at `now`.
    pub fn is_current(&self, now: u64) -> bool {
        now < self.claim.expires
    }
    pub fn as_claim(&self) -> &PremiumClaim {
        &self.claim
    }
    pub fn into_claim(self) -> PremiumClaim {
        self.claim
    }
}

/// The result of checking a peer's `Hello` (SPEC 3.1 steps 5 and 7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelloCheck {
    /// Step 5. On `Err`, close the link with [`Refusal::close_code`] and show
    /// [`Refusal::sentence`].
    pub proof: Result<ValidProof, Refusal>,
    /// Step 7. On `Err`, the link goes to *Premium needed*; see
    /// [`crate::PremiumStatus::of_peer`].
    pub claim: Result<ValidClaim, Refusal>,
}

impl HelloCheck {
    /// The peer's Premium status for the lapse policy.
    pub fn premium_status(&self) -> crate::PremiumStatus {
        crate::PremiumStatus::of_peer(&self.claim)
    }
}
