//! BUILD-PLAN M5 acceptance checks that run on this PC. Test names start with the
//! check number: `check1_*` verification refusals, `check2_*` one test per row of the
//! SPEC 2.7 "If Premium lapses" table, `check3_*` admission (the lead finishes check 3
//! with the session in M2), `check4_*` the release-profile preview rule.
//!
//! Everything here uses the public API only, as `link-core` and `link-agent` will.

use std::task::{Context, Poll, Waker};

use link_entitlement::{
    AccountService, CLOCK_SKEW_SECS, ClaimRenewal, Issuer, JobAction, JobPhase, JobView,
    LapseCause, LapseInput, LapsePolicy, LapseVerdict, LinkPlan, Mode, Offered, OpenAction,
    OwnPremium, PREVIEW_ACCOUNT, Pairing, PremiumStatus, PreviewAccountService, Refusal,
    RunningOnLapse, ServiceError, ServiceFuture, SigningKey, ValidClaim, ValidProof, Verifier,
    admission_allowed, can_pair, can_turn_on_open, fresher, jobs_allowed, lapse_plan,
    message_after_lapse, mode, preview_account_proof, preview_premium_claim, preview_trusted,
    sign_account_proof, sign_premium_claim,
};
use link_proto::{
    AccountProof, DeclineReason, Hello, JobId, JobOffer, JobSize, Msg, PremiumClaim, Requirements,
    Side, TransferId, TransferManifest, TransferPurpose,
};

// ---------------------------------------------------------------- helpers

const NOW: u64 = 1_800_000_000;
const HOUR: u64 = 3_600;
const DAY: u64 = 24 * HOUR;
const OUR_ACCOUNT: &str = "acct-owner-7f3a";
const PEER_KEY: [u8; 32] = [0xb0; 32];

/// A stand-in for the Evani account service's key (the real one does not exist yet).
fn service_key() -> SigningKey {
    SigningKey::from_bytes(&[0x5e; 32])
}

/// A Premium-mode verifier that knows the stand-in service key and refuses preview.
fn verifier() -> Verifier {
    Verifier::with_keys(Some(service_key().verifying_key()), false)
}

fn proof(account: &str, device: [u8; 32], issued: u64, expires: u64) -> AccountProof {
    sign_account_proof(
        &service_key(),
        Issuer::AccountService,
        account,
        device,
        issued,
        expires,
    )
    .unwrap()
}

fn claim(account: &str, issued: u64, expires: u64) -> PremiumClaim {
    sign_premium_claim(
        &service_key(),
        Issuer::AccountService,
        account,
        "premium",
        issued,
        expires,
    )
    .unwrap()
}

fn good_proof() -> AccountProof {
    proof(OUR_ACCOUNT, PEER_KEY, NOW - DAY, NOW + 29 * DAY)
}

fn good_claim() -> PremiumClaim {
    claim(OUR_ACCOUNT, NOW - HOUR, NOW + 6 * DAY)
}

fn valid_claim(issued: u64, expires: u64) -> ValidClaim {
    verifier()
        .verify_claim(&claim(OUR_ACCOUNT, issued, expires), OUR_ACCOUNT, NOW)
        .unwrap()
}

fn valid_proof() -> ValidProof {
    verifier()
        .verify_proof(&good_proof(), OUR_ACCOUNT, &PEER_KEY, NOW)
        .unwrap()
}

fn job(n: u8) -> JobId {
    JobId([n; 16])
}

fn view(n: u8, role: Side, phase: JobPhase) -> JobView {
    JobView {
        job: job(n),
        role,
        phase,
    }
}

fn input<'a>(
    ours: PremiumStatus,
    peer: PremiumStatus,
    open: bool,
    jobs: &'a [JobView],
) -> LapseInput<'a> {
    LapseInput {
        ours,
        peer,
        open_to_jobs: open,
        jobs,
        peer_name: "Omen 16",
    }
}

fn now_or_never<T>(mut f: ServiceFuture<'_, T>) -> Result<T, ServiceError> {
    let mut cx = Context::from_waker(Waker::noop());
    match f.as_mut().poll(&mut cx) {
        Poll::Ready(r) => r,
        Poll::Pending => panic!("the preview service should answer at once"),
    }
}

fn hello(proof: Option<AccountProof>, claim: Option<PremiumClaim>) -> Hello {
    Hello {
        protocol: link_proto::PROTOCOL_VERSION,
        app_version: "0.2.0".into(),
        os: "windows".into(),
        os_version: "11".into(),
        arch: "x86_64".into(),
        device_name: "Omen 16".into(),
        account_proof: proof,
        premium_claim: claim,
        open: true,
        roster: None,
    }
}

fn offer(n: u8) -> Msg {
    Msg::JobOffer(JobOffer {
        job: job(n),
        seq: 1,
        job_type: "selftest.hash".into(),
        title: "Hash".into(),
        requirements: Requirements::default(),
        size: JobSize::default(),
        expected_secs: 10,
        deadline_unix: None,
        credentials: vec![],
        direct_only: true,
        params: vec![],
    })
}

// ------------------------------------------- check 1: verification refusals

#[test]
fn check1_valid_proof_is_accepted() {
    let v = verifier()
        .verify_proof(&good_proof(), OUR_ACCOUNT, &PEER_KEY, NOW)
        .unwrap();
    assert_eq!(v.account(), OUR_ACCOUNT);
    assert_eq!(v.device_key(), &PEER_KEY);
    assert_eq!(v.issuer(), Issuer::AccountService);
    assert!(v.is_current(NOW));
}

#[test]
fn check1_expired_proof_is_refused() {
    let p = proof(OUR_ACCOUNT, PEER_KEY, NOW - 31 * DAY, NOW - DAY);
    let r = verifier().verify_proof(&p, OUR_ACCOUNT, &PEER_KEY, NOW);
    assert_eq!(r, Err(Refusal::ProofExpired));
    // Expiry has no grace: the second it expires it is refused.
    let p = proof(OUR_ACCOUNT, PEER_KEY, NOW - DAY, NOW);
    let r = verifier().verify_proof(&p, OUR_ACCOUNT, &PEER_KEY, NOW);
    assert_eq!(r, Err(Refusal::ProofExpired));
    assert_eq!(
        Refusal::ProofExpired.sentence("Laptop B"),
        "Laptop B's sign-in has run out. Sign in on Laptop B to link again."
    );
}

#[test]
fn check1_wrong_account_proof_is_refused() {
    let p = proof("someone-else", PEER_KEY, NOW - DAY, NOW + DAY);
    let r = verifier().verify_proof(&p, OUR_ACCOUNT, &PEER_KEY, NOW);
    assert_eq!(r, Err(Refusal::ProofWrongAccount));
}

#[test]
fn check1_wrong_device_key_proof_is_refused() {
    // A valid proof for another computer, replayed by the peer.
    let p = proof(OUR_ACCOUNT, [0xc1; 32], NOW - DAY, NOW + DAY);
    let r = verifier().verify_proof(&p, OUR_ACCOUNT, &PEER_KEY, NOW);
    assert_eq!(r, Err(Refusal::ProofWrongDevice));
}

#[test]
fn check1_bad_signature_proof_is_refused() {
    // A flipped signature bit.
    let mut p = good_proof();
    p.signature[10] ^= 0x01;
    assert_eq!(
        verifier().verify_proof(&p, OUR_ACCOUNT, &PEER_KEY, NOW),
        Err(Refusal::ProofBadSignature)
    );
    // An altered field: the expiry stretched by a year.
    let mut p = good_proof();
    p.expires += 365 * DAY;
    assert_eq!(
        verifier().verify_proof(&p, OUR_ACCOUNT, &PEER_KEY, NOW),
        Err(Refusal::ProofBadSignature)
    );
    // An altered account: still "could not be confirmed", never "wrong account".
    let mut p = proof("someone-else", PEER_KEY, NOW - DAY, NOW + DAY);
    p.account = OUR_ACCOUNT.into();
    assert_eq!(
        verifier().verify_proof(&p, OUR_ACCOUNT, &PEER_KEY, NOW),
        Err(Refusal::ProofBadSignature)
    );
    // Signed by a key that is not built in, but claiming to be the account service.
    let forged = sign_account_proof(
        &SigningKey::from_bytes(&[0x66; 32]),
        Issuer::AccountService,
        OUR_ACCOUNT,
        PEER_KEY,
        NOW - DAY,
        NOW + DAY,
    )
    .unwrap();
    assert_eq!(
        verifier().verify_proof(&forged, OUR_ACCOUNT, &PEER_KEY, NOW),
        Err(Refusal::ProofBadSignature)
    );
}

#[test]
fn check1_proof_issued_in_the_future_beyond_the_skew_is_refused() {
    let at_skew = proof(OUR_ACCOUNT, PEER_KEY, NOW + CLOCK_SKEW_SECS, NOW + DAY);
    assert!(
        verifier()
            .verify_proof(&at_skew, OUR_ACCOUNT, &PEER_KEY, NOW)
            .is_ok(),
        "five minutes ahead is within the skew"
    );
    let beyond = proof(OUR_ACCOUNT, PEER_KEY, NOW + CLOCK_SKEW_SECS + 1, NOW + DAY);
    assert_eq!(
        verifier().verify_proof(&beyond, OUR_ACCOUNT, &PEER_KEY, NOW),
        Err(Refusal::ProofIssuedInFuture)
    );
    assert_eq!(CLOCK_SKEW_SECS, 300);
}

#[test]
fn check1_valid_claim_is_accepted() {
    let c = verifier()
        .verify_claim(&good_claim(), OUR_ACCOUNT, NOW)
        .unwrap();
    assert_eq!(c.account(), OUR_ACCOUNT);
    assert_eq!(c.plan(), "premium");
}

#[test]
fn check1_expired_claim_is_refused_as_cannot_be_confirmed() {
    let c = claim(OUR_ACCOUNT, NOW - 8 * DAY, NOW - DAY);
    let r = verifier().verify_claim(&c, OUR_ACCOUNT, NOW);
    assert_eq!(r, Err(Refusal::ClaimExpired));
    assert_eq!(PremiumStatus::of_peer(&r), PremiumStatus::Unconfirmed);
    assert!(
        Refusal::ClaimExpired
            .sentence("Laptop B")
            .ends_with("Go online once to confirm Premium.")
    );
}

#[test]
fn check1_wrong_account_claim_is_refused() {
    let c = claim("someone-else", NOW - HOUR, NOW + DAY);
    let r = verifier().verify_claim(&c, OUR_ACCOUNT, NOW);
    assert_eq!(r, Err(Refusal::ClaimWrongAccount));
    assert_eq!(PremiumStatus::of_peer(&r), PremiumStatus::Missing);
}

#[test]
fn check1_bad_signature_claim_is_refused() {
    let mut c = good_claim();
    c.plan = "premium-forever".into();
    assert_eq!(
        verifier().verify_claim(&c, OUR_ACCOUNT, NOW),
        Err(Refusal::ClaimBadSignature)
    );
    let mut c = good_claim();
    c.signature[63] ^= 0x80;
    assert_eq!(
        verifier().verify_claim(&c, OUR_ACCOUNT, NOW),
        Err(Refusal::ClaimBadSignature)
    );
}

#[test]
fn check1_claim_issued_in_the_future_beyond_the_skew_is_refused() {
    let c = claim(OUR_ACCOUNT, NOW + CLOCK_SKEW_SECS + 1, NOW + DAY);
    assert_eq!(
        verifier().verify_claim(&c, OUR_ACCOUNT, NOW),
        Err(Refusal::ClaimIssuedInFuture)
    );
    let c = claim(OUR_ACCOUNT, NOW + CLOCK_SKEW_SECS, NOW + DAY);
    assert!(verifier().verify_claim(&c, OUR_ACCOUNT, NOW).is_ok());
}

#[test]
fn check1_a_proof_is_never_accepted_as_a_claim() {
    // Same key, same account: the domain prefixes keep the two apart.
    let p = good_proof();
    let as_claim = PremiumClaim {
        account: p.account.clone(),
        plan: "premium".into(),
        issued: p.issued,
        expires: p.expires,
        issuer: p.issuer,
        signature: p.signature.clone(),
    };
    assert_eq!(
        verifier().verify_claim(&as_claim, OUR_ACCOUNT, NOW),
        Err(Refusal::ClaimBadSignature)
    );
}

#[test]
fn check1_missing_damaged_and_unknown_statements_are_refused() {
    let v = verifier();
    assert_eq!(
        v.verify_proof_opt(None, OUR_ACCOUNT, &PEER_KEY, NOW),
        Err(Refusal::ProofMissing)
    );
    assert_eq!(
        v.verify_claim_opt(None, OUR_ACCOUNT, NOW),
        Err(Refusal::ClaimMissing)
    );
    let mut p = good_proof();
    p.signature.pop();
    assert_eq!(
        v.verify_proof(&p, OUR_ACCOUNT, &PEER_KEY, NOW),
        Err(Refusal::ProofMalformed)
    );
    let mut p = good_proof();
    p.account = "x".repeat(10_000);
    assert_eq!(
        v.verify_proof(&p, OUR_ACCOUNT, &PEER_KEY, NOW),
        Err(Refusal::ProofMalformed)
    );
    let mut p = good_proof();
    p.issuer = 9;
    assert_eq!(
        v.verify_proof(&p, OUR_ACCOUNT, &PEER_KEY, NOW),
        Err(Refusal::ProofUnknownSigner)
    );
    let mut c = good_claim();
    c.plan.clear();
    assert_eq!(
        v.verify_claim(&c, OUR_ACCOUNT, NOW),
        Err(Refusal::ClaimMalformed)
    );
    let mut c = good_claim();
    c.issuer = 200;
    assert_eq!(
        v.verify_claim(&c, OUR_ACCOUNT, NOW),
        Err(Refusal::ClaimUnknownSigner)
    );
}

/// Until D8 gives this version the account service's key, nothing the service could
/// sign is accepted by the built-in verifier.
#[test]
fn check1_built_in_verifier_has_no_account_service_key_until_d8() {
    let built_in = Verifier::built_in();
    assert_eq!(
        built_in.verify_proof(&good_proof(), OUR_ACCOUNT, &PEER_KEY, NOW),
        Err(Refusal::ProofUnknownSigner)
    );
    assert_eq!(
        built_in.verify_claim(&good_claim(), OUR_ACCOUNT, NOW),
        Err(Refusal::ClaimUnknownSigner)
    );
}

/// SPEC 3.1 steps 5 and 7 from one received `Hello`.
#[test]
fn check1_hello_check_covers_proof_and_claim() {
    let v = verifier();
    let ok = v.check_hello(
        &hello(Some(good_proof()), Some(good_claim())),
        OUR_ACCOUNT,
        &PEER_KEY,
        NOW,
    );
    assert!(ok.proof.is_ok());
    assert_eq!(ok.premium_status(), PremiumStatus::Valid);

    let no_claim = v.check_hello(
        &hello(Some(good_proof()), None),
        OUR_ACCOUNT,
        &PEER_KEY,
        NOW,
    );
    assert!(
        no_claim.proof.is_ok(),
        "the link is up, but Premium is needed"
    );
    assert_eq!(no_claim.claim, Err(Refusal::ClaimMissing));
    assert_eq!(no_claim.premium_status(), PremiumStatus::Missing);

    let no_proof = v.check_hello(
        &hello(None, Some(good_claim())),
        OUR_ACCOUNT,
        &PEER_KEY,
        NOW,
    );
    let refusal = no_proof.proof.unwrap_err();
    assert_eq!(refusal, Refusal::ProofMissing);
    assert_eq!(refusal.close_code(), Some(link_proto::close_code::ACCOUNT));
    assert_eq!(
        refusal.sentence("Laptop B"),
        "Sign in on Laptop B to link again."
    );
}

proptest::proptest! {
    /// No input from a peer makes verification panic (BUILD-PLAN 1 quality rule).
    #[test]
    fn check1_verification_never_panics(
        account in ".{0,300}",
        plan in ".{0,80}",
        device in proptest::array::uniform32(proptest::num::u8::ANY),
        issued in proptest::num::u64::ANY,
        expires in proptest::num::u64::ANY,
        issuer in proptest::num::u8::ANY,
        signature in proptest::collection::vec(proptest::num::u8::ANY, 0..80),
        now in proptest::num::u64::ANY,
    ) {
        let v = verifier();
        let p = AccountProof { account: account.clone(), device_key: device, issued, expires, issuer, signature: signature.clone() };
        let r = v.verify_proof(&p, OUR_ACCOUNT, &PEER_KEY, now);
        proptest::prop_assert!(r.is_err(), "a random proof never verifies");
        let c = PremiumClaim { account, plan, issued, expires, issuer, signature };
        proptest::prop_assert!(v.verify_claim(&c, OUR_ACCOUNT, now).is_err());
    }
}

// --------------------------- check 2: one test per row of the SPEC 2.7 lapse table

/// Row 1: "A job is running, or its inputs or result are on the way: it is allowed to
/// finish and return its result, within the job's own time limit."
#[test]
fn check2_row1_running_job_and_transfers_on_the_way_finish() {
    let jobs = [
        view(1, Side::Worker, JobPhase::Running),
        view(2, Side::Requester, JobPhase::Sending),
        view(3, Side::Worker, JobPhase::Returning),
        view(4, Side::Requester, JobPhase::Running),
    ];
    let plan = lapse_plan(
        &input(PremiumStatus::Ended, PremiumStatus::Missing, true, &jobs),
        LapsePolicy::D10_DEFAULT,
    );
    assert!(plan.lapsed());
    for d in &plan.jobs {
        assert_eq!(d.action, JobAction::Finish, "{:?}", d.phase);
    }
    assert_eq!(plan.finishing().len(), 4);
    assert!(plan.cancelled().is_empty());
}

/// Row 2: "A job is offered or queued but has not started: cancelled with
/// `not_entitled`. Inputs already sent are deleted from the worker."
#[test]
fn check2_row2_offered_or_queued_job_is_cancelled_not_entitled() {
    let jobs = [
        view(1, Side::Requester, JobPhase::Offered),
        view(2, Side::Worker, JobPhase::Queued),
        view(3, Side::Worker, JobPhase::Accepted),
        view(4, Side::Requester, JobPhase::Queued),
    ];
    let plan = lapse_plan(
        &input(PremiumStatus::Ended, PremiumStatus::Missing, false, &jobs),
        LapsePolicy::D10_DEFAULT,
    );
    for d in &plan.jobs {
        let JobAction::Cancel {
            reason,
            delete_inputs,
        } = d.action
        else {
            panic!("{:?} should be cancelled, got {:?}", d.phase, d.action);
        };
        assert_eq!(reason, DeclineReason::NotEntitled);
        assert_eq!(reason.code(), "not_entitled");
        // The worker deletes inputs it already holds; the requester has none to delete.
        assert_eq!(delete_inputs, d.role == Side::Worker);
    }
    assert_eq!(plan.cancelled(), vec![job(1), job(2), job(3), job(4)]);
    assert!(plan.finishing().is_empty());
}

/// Row 3: "'Open to jobs' is on: it turns off on both laptops and cannot be turned
/// back on."
#[test]
fn check2_row3_open_to_jobs_turns_off_on_both_laptops_and_stays_off() {
    // Premium belongs to the account: both laptops' renewals say it ended.
    for laptop in ["this PC", "Omen 16"] {
        let plan = lapse_plan(
            &input(PremiumStatus::Ended, PremiumStatus::Missing, true, &[]),
            LapsePolicy::D10_DEFAULT,
        );
        assert_eq!(plan.open_to_jobs, OpenAction::TurnOff, "{laptop}");
        let already_off = lapse_plan(
            &input(PremiumStatus::Ended, PremiumStatus::Missing, false, &[]),
            LapsePolicy::D10_DEFAULT,
        );
        assert_eq!(already_off.open_to_jobs, OpenAction::KeepOff, "{laptop}");
    }
    // It cannot be turned back on while Premium is not valid, whatever the reason.
    for s in [
        PremiumStatus::Ended,
        PremiumStatus::Unconfirmed,
        PremiumStatus::Missing,
    ] {
        assert!(can_turn_on_open(s).is_err(), "{s:?}");
    }
    assert_eq!(
        can_turn_on_open(PremiumStatus::Ended),
        Err("Evani Premium has ended. New jobs need Premium.")
    );
    assert_eq!(can_turn_on_open(PremiumStatus::Valid), Ok(()));
}

/// Row 3, mesh detail (SPEC 10.8): a computer that still holds a valid claim sets the
/// lapsed peer aside and hands it its claim, but its own switch is not touched by one
/// peer.
#[test]
fn check2_row3_a_peer_without_premium_is_set_aside_not_our_switch() {
    let plan = lapse_plan(
        &input(PremiumStatus::Valid, PremiumStatus::Missing, true, &[]),
        LapsePolicy::D10_DEFAULT,
    );
    assert_eq!(plan.cause, Some(LapseCause::PeerNotConfirmed));
    assert_eq!(plan.open_to_jobs, OpenAction::Unchanged);
    assert!(plan.hand_over_our_claim);
    assert!(!plan.new_jobs_allowed);
    assert_eq!(
        plan.message.as_deref(),
        Some("Omen 16 could not confirm Evani Premium. New jobs with Omen 16 wait until it does.")
    );
}

/// Row 4: "New offers: not sent, and not accepted."
#[test]
fn check2_row4_new_offers_are_not_sent_and_not_accepted() {
    for (ours, peer) in [
        (PremiumStatus::Ended, PremiumStatus::Valid),
        (PremiumStatus::Valid, PremiumStatus::Ended),
        (PremiumStatus::Unconfirmed, PremiumStatus::Unconfirmed),
        (PremiumStatus::Missing, PremiumStatus::Valid),
        (PremiumStatus::Valid, PremiumStatus::Missing),
    ] {
        // Not sent (requester side) and not accepted (worker side): both use the same
        // gate, which declines with `not_entitled`.
        assert_eq!(
            jobs_allowed(ours, peer),
            Err(DeclineReason::NotEntitled),
            "{ours:?} {peer:?}"
        );
        let plan = lapse_plan(&input(ours, peer, true, &[]), LapsePolicy::D10_DEFAULT);
        assert!(!plan.new_jobs_allowed);
    }
    assert_eq!(
        message_after_lapse(&offer(9), &[]),
        LapseVerdict::RefuseNewJob
    );
    assert_eq!(
        jobs_allowed(PremiumStatus::Valid, PremiumStatus::Valid),
        Ok(())
    );
}

/// Row 5: "A result is waiting to be collected: still collectable for the normal
/// retention period (section 5.4), then deleted."
#[test]
fn check2_row5_a_waiting_result_stays_collectable() {
    let jobs = [
        view(1, Side::Worker, JobPhase::ResultWaiting),
        view(2, Side::Requester, JobPhase::ResultWaiting),
    ];
    let plan = lapse_plan(
        &input(PremiumStatus::Ended, PremiumStatus::Missing, false, &jobs),
        LapsePolicy::D10_DEFAULT,
    );
    for d in &plan.jobs {
        assert_eq!(d.action, JobAction::KeepResult);
    }
    // Its messages (the result transfer and the acknowledgement) still pass.
    let finishing = plan.finishing();
    let ack = Msg::ResultAck {
        job: job(1),
        seq: 7,
    };
    assert_eq!(message_after_lapse(&ack, &finishing), LapseVerdict::Allow);
    let manifest = Msg::TransferManifest(TransferManifest {
        transfer: TransferId([1; 16]),
        purpose: TransferPurpose::JobResult(job(2)),
        chunk_size: 1 << 20,
        files: vec![],
    });
    assert_eq!(
        message_after_lapse(&manifest, &finishing),
        LapseVerdict::Allow
    );
    assert_eq!(plan.link, LinkPlan::FinishingJobs);
}

/// Row 6: "The link stays up only as long as needed to finish running jobs and collect
/// results."
#[test]
fn check2_row6_the_link_stays_up_only_while_jobs_finish() {
    let jobs = [
        view(1, Side::Worker, JobPhase::Running),
        view(2, Side::Requester, JobPhase::Offered),
    ];
    let busy = lapse_plan(
        &input(PremiumStatus::Ended, PremiumStatus::Missing, false, &jobs),
        LapsePolicy::D10_DEFAULT,
    );
    assert_eq!(busy.link, LinkPlan::FinishingJobs);
    let finishing = busy.finishing();
    // The running job's messages pass; the cancelled one's are dropped quietly.
    let progress = |n| Msg::JobProgress {
        job: job(n),
        seq: 3,
        permille: 500,
        note: String::new(),
    };
    assert_eq!(
        message_after_lapse(&progress(1), &finishing),
        LapseVerdict::Allow
    );
    assert_eq!(
        message_after_lapse(&progress(2), &finishing),
        LapseVerdict::Ignore
    );
    // Premium-needed messages pass; reports and updates are dropped, not violations.
    assert_eq!(
        message_after_lapse(&Msg::KeepAlive { n: 1 }, &finishing),
        LapseVerdict::Allow
    );
    assert_eq!(
        message_after_lapse(&Msg::PremiumClaim(good_claim()), &finishing),
        LapseVerdict::Allow
    );
    assert_eq!(
        message_after_lapse(&Msg::JournalSync { entries: vec![] }, &finishing),
        LapseVerdict::Allow
    );
    assert_eq!(
        message_after_lapse(
            &Msg::Resources(link_proto::ResourceReport::default()),
            &finishing
        ),
        LapseVerdict::Ignore
    );

    // Once nothing is left to finish, the link only waits for a fresher claim.
    let idle = lapse_plan(
        &input(PremiumStatus::Ended, PremiumStatus::Missing, false, &[]),
        LapsePolicy::D10_DEFAULT,
    );
    assert_eq!(idle.link, LinkPlan::PremiumNeeded);
    assert!(idle.finishing().is_empty());
    // And with both claims valid, the link is ready.
    let ready = lapse_plan(
        &input(PremiumStatus::Valid, PremiumStatus::Valid, true, &jobs),
        LapsePolicy::D10_DEFAULT,
    );
    assert_eq!(ready.link, LinkPlan::Ready);
    assert!(ready.jobs.iter().all(|d| d.action == JobAction::Continue));
}

/// Row 7: "The pairing: kept. Pinned keys stay, so renewing Premium brings Evani.Link
/// back with no new pairing."
#[test]
fn check2_row7_the_pairing_is_kept() {
    for ours in [
        PremiumStatus::Ended,
        PremiumStatus::Unconfirmed,
        PremiumStatus::Missing,
        PremiumStatus::Valid,
    ] {
        for peer in [PremiumStatus::Valid, PremiumStatus::Missing] {
            let plan = lapse_plan(&input(ours, peer, true, &[]), LapsePolicy::D10_DEFAULT);
            assert_eq!(plan.pairing, Pairing::Kept);
        }
    }
    // This crate cannot touch the paired list at all: it does not depend on the crates
    // that hold it.
    let manifest = include_str!("../Cargo.toml");
    let deps = manifest
        .split("[dependencies]")
        .nth(1)
        .unwrap_or_default()
        .split("\n[")
        .next()
        .unwrap_or_default();
    for forbidden in ["link-trust", "link-core", "link-agent"] {
        assert!(!deps.contains(forbidden), "depends on {forbidden}");
    }
}

/// The sentence of SPEC 2.7: "On both laptops the app says: 'Evani Premium has
/// ended. The running job will finish. New jobs need Premium.'"
#[test]
fn check2_the_spec_sentence_is_shown_on_both_laptops() {
    let running_here = [view(1, Side::Worker, JobPhase::Running)];
    let running_there = [view(1, Side::Requester, JobPhase::Running)];
    for jobs in [&running_here[..], &running_there[..]] {
        let plan = lapse_plan(
            &input(PremiumStatus::Ended, PremiumStatus::Missing, true, jobs),
            LapsePolicy::D10_DEFAULT,
        );
        assert_eq!(
            plan.message.as_deref(),
            Some("Evani Premium has ended. The running job will finish. New jobs need Premium.")
        );
    }
    let none = lapse_plan(
        &input(PremiumStatus::Ended, PremiumStatus::Missing, true, &[]),
        LapsePolicy::D10_DEFAULT,
    );
    assert_eq!(
        none.message.as_deref(),
        Some("Evani Premium has ended. New jobs need Premium.")
    );
    let two = [
        view(1, Side::Worker, JobPhase::Running),
        view(2, Side::Worker, JobPhase::Returning),
    ];
    let plan = lapse_plan(
        &input(PremiumStatus::Ended, PremiumStatus::Missing, true, &two),
        LapsePolicy::D10_DEFAULT,
    );
    assert_eq!(
        plan.message.as_deref(),
        Some("Evani Premium has ended. The 2 running jobs will finish. New jobs need Premium.")
    );
}

/// SPEC 2.7 "If Premium cannot be confirmed": both offline longer than the claim
/// lasts. Treated as a lapse until either goes online once.
#[test]
fn check2_premium_that_cannot_be_confirmed_is_treated_as_a_lapse() {
    let v = verifier();
    // Our claim ran out a day ago and the renewal could not reach the service.
    let mut own = OwnPremium::new();
    own.renewed(
        &ClaimRenewal::Premium(claim(OUR_ACCOUNT, NOW - 8 * DAY, NOW + DAY)),
        &v,
        OUR_ACCOUNT,
        NOW - 7 * DAY,
    )
    .unwrap();
    let later = NOW + 2 * DAY;
    assert_eq!(own.status(later), PremiumStatus::Unconfirmed);
    assert!(
        own.present(later).is_none(),
        "an expired claim is not presented"
    );
    // The partner's claim ran out too.
    let peer = PremiumStatus::of_peer(&v.verify_claim(
        &claim(OUR_ACCOUNT, NOW - 8 * DAY, NOW),
        OUR_ACCOUNT,
        later,
    ));
    assert_eq!(peer, PremiumStatus::Unconfirmed);

    let jobs = [
        view(1, Side::Worker, JobPhase::Running),
        view(2, Side::Requester, JobPhase::Queued),
    ];
    let plan = lapse_plan(
        &input(own.status(later), peer, true, &jobs),
        LapsePolicy::D10_DEFAULT,
    );
    assert_eq!(plan.cause, Some(LapseCause::CannotConfirm));
    assert_eq!(plan.open_to_jobs, OpenAction::TurnOff);
    assert!(!plan.new_jobs_allowed);
    assert_eq!(plan.jobs[0].action, JobAction::Finish);
    assert!(matches!(plan.jobs[1].action, JobAction::Cancel { .. }));
    assert_eq!(
        plan.message.as_deref(),
        Some(
            "Premium could not be checked. The running job will finish. Go online once to confirm Premium."
        )
    );
    assert_eq!(
        can_turn_on_open(own.status(later)),
        Err("Go online once to confirm Premium.")
    );

    // One of the two goes online once: a fresh claim restores everything.
    own.renewed(
        &ClaimRenewal::Premium(claim(OUR_ACCOUNT, later, later + 7 * DAY)),
        &v,
        OUR_ACCOUNT,
        later,
    )
    .unwrap();
    assert_eq!(own.status(later), PremiumStatus::Valid);
    assert!(
        own.should_hand_over(peer, later),
        "we hand the partner our claim"
    );
}

/// SPEC 2.7: "When Premium is renewed, the next claim restores everything at the next
/// handshake." No new pairing is needed.
#[test]
fn check2_renewed_premium_restores_everything() {
    let v = verifier();
    let mut own = OwnPremium::new();
    own.renewed(&ClaimRenewal::NoPremium { at: NOW }, &v, OUR_ACCOUNT, NOW)
        .unwrap();
    assert_eq!(own.status(NOW), PremiumStatus::Ended);
    let later = NOW + 3 * DAY;
    own.renewed(
        &ClaimRenewal::Premium(claim(OUR_ACCOUNT, later, later + 7 * DAY)),
        &v,
        OUR_ACCOUNT,
        later,
    )
    .unwrap();
    assert_eq!(own.status(later), PremiumStatus::Valid);
    let plan = lapse_plan(
        &input(own.status(later), PremiumStatus::Valid, false, &[]),
        LapsePolicy::D10_DEFAULT,
    );
    assert!(!plan.lapsed());
    assert!(plan.new_jobs_allowed);
    assert_eq!(plan.link, LinkPlan::Ready);
    assert_eq!(plan.message, None);
    assert_eq!(can_turn_on_open(own.status(later)), Ok(()));
}

/// D10 is the owner's call; the spec default is wired in, the alternative is one
/// constant away.
#[test]
fn check2_d10_default_lets_the_running_job_finish_and_the_alternative_stops_it() {
    assert_eq!(LapsePolicy::default(), LapsePolicy::D10_DEFAULT);
    assert_eq!(LapsePolicy::D10_DEFAULT.running, RunningOnLapse::Finish);
    let jobs = [
        view(1, Side::Worker, JobPhase::Running),
        view(2, Side::Worker, JobPhase::Sending),
        view(3, Side::Worker, JobPhase::Returning),
    ];
    let stop = LapsePolicy {
        running: RunningOnLapse::Stop,
    };
    let plan = lapse_plan(
        &input(PremiumStatus::Ended, PremiumStatus::Missing, false, &jobs),
        stop,
    );
    assert!(matches!(
        plan.jobs[0].action,
        JobAction::Cancel {
            delete_inputs: true,
            ..
        }
    ));
    assert!(matches!(plan.jobs[1].action, JobAction::Cancel { .. }));
    assert_eq!(
        plan.jobs[2].action,
        JobAction::Finish,
        "a result on its way still arrives"
    );
}

/// Pairing needs a valid claim on both computers (SPEC 2.2 step 5).
#[test]
fn check2_pairing_needs_premium_on_both_computers() {
    assert_eq!(
        can_pair(PremiumStatus::Valid, PremiumStatus::Valid, "Omen 16"),
        Ok(())
    );
    assert_eq!(
        can_pair(PremiumStatus::Missing, PremiumStatus::Valid, "Omen 16"),
        Err("Evani.Link needs Evani Premium.".to_owned())
    );
    assert_eq!(
        can_pair(PremiumStatus::Valid, PremiumStatus::Missing, "Omen 16"),
        Err("Evani.Link needs Evani Premium, and Omen 16 has not confirmed it.".to_owned())
    );
}

// ------------------------------------------------- fresher claims between peers

#[test]
fn fresher_picks_the_later_issued_current_claim() {
    let old = valid_claim(NOW - 2 * DAY, NOW + 5 * DAY);
    let new = valid_claim(NOW - HOUR, NOW + 6 * DAY);
    assert_eq!(fresher(Some(&old), Some(&new), NOW), Some(&new));
    assert_eq!(fresher(Some(&new), Some(&old), NOW), Some(&new));
    assert_eq!(fresher(None, Some(&old), NOW), Some(&old));
    assert_eq!(fresher(None, None, NOW), None);
    // A tie keeps the one already held.
    let twin = valid_claim(NOW - HOUR, NOW + 6 * DAY);
    assert!(std::ptr::eq(
        fresher(Some(&new), Some(&twin), NOW).unwrap(),
        &new
    ));
    // A claim that is no longer current never wins.
    assert_eq!(fresher(Some(&new), Some(&old), NOW + 6 * DAY), None);
    assert_eq!(fresher(Some(&old), Some(&new), NOW + 5 * DAY), Some(&new));
}

#[test]
fn a_computer_without_internet_stays_entitled_through_its_partner() {
    let v = verifier();
    let mut own = OwnPremium::new();
    own.renewed(
        &ClaimRenewal::Premium(claim(OUR_ACCOUNT, NOW - 6 * DAY, NOW + DAY)),
        &v,
        OUR_ACCOUNT,
        NOW - 6 * DAY,
    )
    .unwrap();
    // The partner renewed this morning and hands its claim over on the link.
    let partner = claim(OUR_ACCOUNT, NOW - HOUR, NOW + 7 * DAY);
    assert_eq!(
        own.offered(&partner, &v, OUR_ACCOUNT, NOW),
        Offered::Adopted
    );
    assert_eq!(own.status(NOW + 3 * DAY), PremiumStatus::Valid);
    // Handing back our older one changes nothing.
    let older = claim(OUR_ACCOUNT, NOW - 6 * DAY, NOW + DAY);
    assert_eq!(
        own.offered(&older, &v, OUR_ACCOUNT, NOW),
        Offered::NotFresher
    );
    // A claim for another account is refused.
    let other = claim("someone-else", NOW, NOW + DAY);
    assert_eq!(
        own.offered(&other, &v, OUR_ACCOUNT, NOW),
        Offered::Refused(Refusal::ClaimWrongAccount)
    );
}

#[test]
fn after_premium_ends_older_claims_from_peers_do_not_bring_it_back() {
    let v = verifier();
    let mut own = OwnPremium::new();
    own.renewed(&ClaimRenewal::NoPremium { at: NOW }, &v, OUR_ACCOUNT, NOW)
        .unwrap();
    // The partner still holds a claim from before the end: it does not count.
    let stale = claim(OUR_ACCOUNT, NOW - DAY, NOW + 6 * DAY);
    assert_eq!(
        own.offered(&stale, &v, OUR_ACCOUNT, NOW + HOUR),
        Offered::FromBeforeEnd
    );
    assert_eq!(own.status(NOW + HOUR), PremiumStatus::Ended);
    assert!(own.present(NOW + HOUR).is_none());
    // A claim issued after the end (Premium renewed) does.
    let renewed = claim(OUR_ACCOUNT, NOW + 2 * HOUR, NOW + 7 * DAY);
    assert_eq!(
        own.offered(&renewed, &v, OUR_ACCOUNT, NOW + 3 * HOUR),
        Offered::Adopted
    );
    assert_eq!(own.status(NOW + 3 * HOUR), PremiumStatus::Valid);
    assert_eq!(own.ended_at(), None);
}

#[test]
fn saved_state_restores_with_an_expired_claim_as_cannot_be_confirmed() {
    let v = verifier();
    let saved = claim(OUR_ACCOUNT, NOW - 8 * DAY, NOW - DAY);
    let own = OwnPremium::restore(Some(&saved), None, &v, OUR_ACCOUNT, NOW);
    assert_eq!(own.status(NOW), PremiumStatus::Unconfirmed);
    // A saved claim for another account is dropped.
    let wrong = claim("someone-else", NOW - HOUR, NOW + DAY);
    let own = OwnPremium::restore(Some(&wrong), None, &v, OUR_ACCOUNT, NOW);
    assert_eq!(own.status(NOW), PremiumStatus::Missing);
    let ended = OwnPremium::restore(None, Some(NOW - DAY), &v, OUR_ACCOUNT, NOW);
    assert_eq!(ended.status(NOW), PremiumStatus::Ended);
    // A saved claim issued after the end means Premium was renewed meanwhile.
    let renewed = claim(OUR_ACCOUNT, NOW - HOUR, NOW + DAY);
    let own = OwnPremium::restore(Some(&renewed), Some(NOW - DAY), &v, OUR_ACCOUNT, NOW);
    assert_eq!(own.status(NOW), PremiumStatus::Valid);
    assert_eq!(own.ended_at(), None);
    let mut cleared = OwnPremium::restore(Some(&saved), None, &v, OUR_ACCOUNT, NOW);
    cleared.clear();
    assert_eq!(cleared, OwnPremium::new());
}

// ------------------------------------- check 3: the account service never adds a device

/// BUILD-PLAN M5 check 3 (this crate's part): a valid proof never admits an unpinned
/// key. The lead finishes check 3 in M2 with the session and the paired-list file.
#[test]
fn check3_a_valid_proof_never_admits_an_unpinned_key() {
    let proof = Ok(valid_proof());
    assert!(!admission_allowed(false, &proof));
    // Also a valid preview proof, with a verifier that trusts preview.
    let preview = Verifier::with_keys(None, true).verify_proof(
        &preview_account_proof(PEER_KEY, NOW).unwrap(),
        PREVIEW_ACCOUNT,
        &PEER_KEY,
        NOW,
    );
    assert!(preview.is_ok());
    assert!(!admission_allowed(false, &preview));
}

#[test]
fn check3_a_pinned_key_with_a_valid_proof_is_admitted() {
    assert!(admission_allowed(true, &Ok(valid_proof())));
}

#[test]
fn check3_a_pinned_key_with_a_refused_proof_is_not_admitted() {
    for r in Refusal::ALL {
        assert!(!admission_allowed(true, &Err(r)), "{r:?}");
        assert!(!admission_allowed(false, &Err(r)), "{r:?}");
    }
}

proptest::proptest! {
    /// Whatever proof arrives, admission implies the key was pinned.
    #[test]
    fn check3_admission_always_needs_the_pin(
        pinned in proptest::bool::ANY,
        device in proptest::array::uniform32(proptest::num::u8::ANY),
        account_matches in proptest::bool::ANY,
        offset in 0u64..(60 * DAY),
    ) {
        let account = if account_matches { OUR_ACCOUNT } else { "other" };
        let p = proof(account, device, NOW - offset, NOW + DAY);
        let checked = verifier().verify_proof(&p, OUR_ACCOUNT, &device, NOW);
        if admission_allowed(pinned, &checked) {
            proptest::prop_assert!(pinned);
            proptest::prop_assert!(checked.is_ok());
        }
    }
}

// ----------------------------------- check 4: preview statements and the build profile

/// Any profile: a verifier that does not trust preview refuses preview statements
/// with the right reasons.
#[test]
fn check4_a_premium_verifier_refuses_preview_statements() {
    let premium_only = Verifier::with_keys(None, false);
    assert!(!premium_only.trusts_preview());
    let p = preview_account_proof(PEER_KEY, NOW).unwrap();
    assert_eq!(
        premium_only.verify_proof(&p, PREVIEW_ACCOUNT, &PEER_KEY, NOW),
        Err(Refusal::ProofPreviewNotAccepted)
    );
    let c = preview_premium_claim(NOW).unwrap();
    assert_eq!(
        premium_only.verify_claim(&c, PREVIEW_ACCOUNT, NOW),
        Err(Refusal::ClaimPreviewNotAccepted)
    );
}

/// Debug builds trust preview statements and say so on the status route.
#[cfg(debug_assertions)]
#[test]
fn check4_debug_build_trusts_preview_and_reports_preview_mode() {
    assert!(preview_trusted());
    assert_eq!(mode(), Mode::Preview);
    assert_eq!(mode().sentence(), "Preview: Premium not checked");
    let v = Verifier::built_in();
    assert!(v.trusts_preview());
    let service = PreviewAccountService::with_clock(PEER_KEY, || NOW);
    let signed = now_or_never(service.sign_in()).unwrap();
    assert!(
        v.verify_proof(&signed.proof, PREVIEW_ACCOUNT, &PEER_KEY, NOW)
            .is_ok()
    );
    let ClaimRenewal::Premium(c) = signed.premium else {
        panic!("preview always has Premium");
    };
    assert!(v.verify_claim(&c, PREVIEW_ACCOUNT, NOW).is_ok());
    assert!(link_entitlement::premium_ok(&PEER_KEY));
}

/// A release build without the `preview` feature refuses preview statements, and the
/// status route says "Premium". Run with `cargo test -p link-entitlement --release`.
#[cfg(all(not(debug_assertions), not(feature = "preview")))]
#[test]
fn check4_release_build_without_preview_feature_refuses_preview() {
    assert!(!preview_trusted());
    assert_eq!(mode(), Mode::Premium);
    assert_eq!(mode().sentence(), "Premium");
    let v = Verifier::built_in();
    assert!(!v.trusts_preview());
    let p = preview_account_proof(PEER_KEY, NOW).unwrap();
    assert_eq!(
        v.verify_proof(&p, PREVIEW_ACCOUNT, &PEER_KEY, NOW),
        Err(Refusal::ProofPreviewNotAccepted)
    );
    let c = preview_premium_claim(NOW).unwrap();
    assert_eq!(
        v.verify_claim(&c, PREVIEW_ACCOUNT, NOW),
        Err(Refusal::ClaimPreviewNotAccepted)
    );
    // The preview source refuses to make statements nobody would accept.
    let service = PreviewAccountService::with_clock(PEER_KEY, || NOW);
    assert_eq!(
        now_or_never(service.sign_in()).unwrap_err(),
        ServiceError::PreviewNotAllowed
    );
    // The spike-compatible check fails closed.
    assert!(!link_entitlement::premium_ok(&PEER_KEY));
}

/// D8 "Preview": a release build with the `preview` feature trusts preview
/// statements and says so. Run with
/// `cargo test -p link-entitlement --release --features preview`.
#[cfg(all(not(debug_assertions), feature = "preview"))]
#[test]
fn check4_release_build_with_preview_feature_trusts_preview() {
    assert!(preview_trusted());
    assert_eq!(mode(), Mode::Preview);
    assert_eq!(mode().sentence(), "Preview: Premium not checked");
    let v = Verifier::built_in();
    let p = preview_account_proof(PEER_KEY, NOW).unwrap();
    assert!(v.verify_proof(&p, PREVIEW_ACCOUNT, &PEER_KEY, NOW).is_ok());
    let service = PreviewAccountService::with_clock(PEER_KEY, || NOW);
    assert!(now_or_never(service.sign_in()).is_ok());
}
