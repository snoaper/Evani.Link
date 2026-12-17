//! The link's state machine (SPEC 3.1, 3.2, 2.7; BUILD-PLAN M2).
//!
//! ```text
//! connecting --> authenticating --> version check --> Premium check --> ready
//!                                         |                 |
//!                                         v                 v
//!                                   update needed     Premium needed
//! ```
//!
//! Pure logic, no I/O: the session feeds it events and asks it which messages are
//! allowed. The order of checks follows commit c6e3f96: the version check comes
//! first, Premium second.

use link_proto::{AccountProof, DeclineReason, Hello, MsgClass, PremiumClaim};

/// Where a link is (SPEC 3.1 "Link states", plus the waiting states of SPEC 1.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LinkState {
    /// Dialling or waiting for the other side, no connection yet.
    Connecting,
    /// Connected; key and pin checked; waiting for a direct path and `Hello`.
    Authenticating,
    /// Both `Hello`s in; comparing versions.
    VersionCheck,
    /// Versions match; checking the other side's Premium claim.
    PremiumCheck,
    /// Ready for jobs.
    Ready,
    /// App versions differ (SPEC 3.2): only hello, update messages, keep-alive, goodbye.
    UpdateNeeded,
    /// This side is installing an update.
    Updating,
    /// The other side's Premium claim is not valid (SPEC 2.7).
    PremiumNeeded,
    /// Lost the link; trying again (SPEC 1.5: "reconnecting" after 15 s of silence).
    Reconnecting,
    /// The other side said it is going to sleep (SPEC 8.1).
    Asleep,
    /// Paired and trying, but no direct path yet ("Direct only" on, SPEC 6.3).
    WaitingDirect,
    /// Closed for good (unpaired, refused, quitting).
    Closed,
}

impl LinkState {
    /// One word, for logs and the local API.
    pub fn tag(&self) -> &'static str {
        match self {
            LinkState::Connecting => "connecting",
            LinkState::Authenticating => "authenticating",
            LinkState::VersionCheck => "version_check",
            LinkState::PremiumCheck => "premium_check",
            LinkState::Ready => "ready",
            LinkState::UpdateNeeded => "update_needed",
            LinkState::Updating => "updating",
            LinkState::PremiumNeeded => "premium_needed",
            LinkState::Reconnecting => "reconnecting",
            LinkState::Asleep => "asleep",
            LinkState::WaitingDirect => "waiting_direct",
            LinkState::Closed => "closed",
        }
    }

    /// The handshake is over and the link carries messages.
    pub fn is_linked(&self) -> bool {
        matches!(
            self,
            LinkState::Ready
                | LinkState::UpdateNeeded
                | LinkState::PremiumNeeded
                | LinkState::Updating
        )
    }
}

/// Checks of the other side's account proof and Premium claim. `link-agent` plugs
/// in `link-entitlement`; tests use fixed answers.
pub trait Entitlement: Send + Sync {
    /// SPEC 3.1 step 5: a valid proof for the same account, bound to `peer_key`.
    fn check_account(
        &self,
        proof: Option<&AccountProof>,
        peer_key: &[u8; 32],
    ) -> Result<(), String>;
    /// SPEC 3.1 step 7: the other side's claim is valid and for the same account.
    fn check_premium(&self, claim: Option<&PremiumClaim>) -> Result<(), String>;
    /// This computer's own claim is valid right now.
    fn own_premium_ok(&self) -> bool;
}

/// What the handshake decided after both `Hello`s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelloOutcome {
    /// SPEC 3.1 steps 5-7 all passed: send capabilities and resources, then ready.
    Ready,
    /// Step 6: app versions differ.
    UpdateNeeded {
        ours: String,
        theirs: String,
        message: String,
    },
    /// Step 7: the other side's Premium claim is not valid.
    PremiumNeeded { message: String },
    /// Step 5 failed, or the link protocols differ: disconnect.
    Disconnect { code: u32, message: String },
}

impl HelloOutcome {
    pub fn state(&self) -> LinkState {
        match self {
            HelloOutcome::Ready => LinkState::Ready,
            HelloOutcome::UpdateNeeded { .. } => LinkState::UpdateNeeded,
            HelloOutcome::PremiumNeeded { .. } => LinkState::PremiumNeeded,
            HelloOutcome::Disconnect { .. } => LinkState::Closed,
        }
    }
}

/// SPEC 3.1 steps 4 to 7, in order, on the two `Hello` messages.
pub fn evaluate_hello(
    ours: &Hello,
    theirs: &Hello,
    peer_key: &[u8; 32],
    peer_name: &str,
    ent: &dyn Entitlement,
) -> HelloOutcome {
    if ours.protocol != theirs.protocol {
        return HelloOutcome::Disconnect {
            code: link_proto::close_code::PROTOCOL_MISMATCH,
            message: format!(
                "Not connected: {peer_name} runs a different kind of Evani.Link (link protocol {} \
                 here, {} there). Both computers must run the same version. Nothing was sent.",
                ours.protocol, theirs.protocol
            ),
        };
    }
    if let Err(why) = ent.check_account(theirs.account_proof.as_ref(), peer_key) {
        return HelloOutcome::Disconnect {
            code: link_proto::close_code::ACCOUNT,
            message: format!("Not connected to {peer_name}: {why}"),
        };
    }
    if ours.app_version != theirs.app_version {
        return HelloOutcome::UpdateNeeded {
            ours: ours.app_version.clone(),
            theirs: theirs.app_version.clone(),
            message: format!(
                "{peer_name} runs Evani.Link {} and this computer runs {}. Jobs wait until both \
                 are on the same version.",
                theirs.app_version, ours.app_version
            ),
        };
    }
    if let Err(why) = ent.check_premium(theirs.premium_claim.as_ref()) {
        return HelloOutcome::PremiumNeeded {
            message: format!("{peer_name}: {why} New jobs need Premium."),
        };
    }
    HelloOutcome::Ready
}

/// Why a message is refused in the current state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    /// A job offer: decline it with this reason (SPEC 3.2, 2.7).
    Decline(DeclineReason),
    /// Anything else out of place: drop it and log it.
    Drop(&'static str),
}

/// Which messages a state allows (SPEC 3.1 last paragraph, 3.2 second bullet).
/// `job_running`: the message belongs to a job that was already running when
/// Premium lapsed (those may finish, SPEC 2.7).
pub fn allowed(state: LinkState, class: MsgClass, job_running: bool) -> Result<(), Refused> {
    use MsgClass::*;
    match state {
        LinkState::Ready => Ok(()),
        LinkState::UpdateNeeded | LinkState::Updating => match class {
            Hello | Update | KeepAlive | Goodbye => Ok(()),
            NewJob => Err(Refused::Decline(DeclineReason::VersionMismatch)),
            // A job that started before the versions drifted finishes (SPEC 8 row
            // "Versions drift mid-job").
            RunningJob | JobReply if job_running => Ok(()),
            _ => Err(Refused::Drop("not allowed while the versions differ")),
        },
        LinkState::PremiumNeeded => match class {
            Hello | Premium | KeepAlive | Goodbye => Ok(()),
            NewJob => Err(Refused::Decline(DeclineReason::NotEntitled)),
            RunningJob | JobReply if job_running => Ok(()),
            _ => Err(Refused::Drop("not allowed while Premium is needed")),
        },
        LinkState::VersionCheck | LinkState::PremiumCheck | LinkState::Authenticating => {
            match class {
                Hello | KeepAlive | Goodbye => Ok(()),
                NewJob => Err(Refused::Decline(DeclineReason::VersionMismatch)),
                _ => Err(Refused::Drop("the handshake is not finished")),
            }
        }
        LinkState::Connecting
        | LinkState::Reconnecting
        | LinkState::Asleep
        | LinkState::WaitingDirect
        | LinkState::Closed => Err(Refused::Drop("the link is not up")),
    }
}

/// Events that move a link between states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkEvent {
    Dialling,
    Connected,
    DirectPathOpen,
    NoDirectPathYet,
    HellosExchanged(HelloOutcome),
    /// A fresher valid Premium claim arrived while in *Premium needed*.
    PremiumRenewed,
    /// Our or their Premium lapsed while ready.
    PremiumLapsed,
    UpdateStarted,
    GoodbyeSleeping,
    GoodbyeOther,
    Silence,
    Lost,
    Unpaired,
}

/// The state after `event`.
pub fn next(state: LinkState, event: &LinkEvent) -> LinkState {
    use LinkEvent as E;
    use LinkState as S;
    match (state, event) {
        (S::Closed, _) => S::Closed,
        (_, E::Unpaired) => S::Closed,
        (_, E::Dialling) => S::Connecting,
        (S::Connecting | S::Reconnecting | S::Asleep | S::WaitingDirect, E::Connected) => {
            S::Authenticating
        }
        (S::Authenticating | S::WaitingDirect, E::NoDirectPathYet) => S::WaitingDirect,
        (S::Authenticating | S::WaitingDirect, E::DirectPathOpen) => S::VersionCheck,
        (S::VersionCheck | S::PremiumCheck, E::HellosExchanged(o)) => o.state(),
        (S::PremiumNeeded, E::PremiumRenewed) => S::Ready,
        (S::Ready, E::PremiumLapsed) => S::PremiumNeeded,
        (S::UpdateNeeded, E::UpdateStarted) => S::Updating,
        (_, E::GoodbyeSleeping) => S::Asleep,
        (_, E::GoodbyeOther) => S::Reconnecting,
        (S::Asleep, E::Silence | E::Lost) => S::Asleep,
        (_, E::Silence | E::Lost) => S::Reconnecting,
        (s, _) => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use link_proto::MsgClass;

    struct Fixed {
        account: Result<(), String>,
        premium: Result<(), String>,
    }
    impl Entitlement for Fixed {
        fn check_account(&self, _: Option<&AccountProof>, _: &[u8; 32]) -> Result<(), String> {
            self.account.clone()
        }
        fn check_premium(&self, _: Option<&PremiumClaim>) -> Result<(), String> {
            self.premium.clone()
        }
        fn own_premium_ok(&self) -> bool {
            self.premium.is_ok()
        }
    }

    fn hello(v: &str) -> Hello {
        Hello {
            protocol: link_proto::PROTOCOL_VERSION,
            app_version: v.into(),
            os: "windows".into(),
            os_version: "11".into(),
            arch: "x86_64".into(),
            device_name: "B".into(),
            account_proof: None,
            premium_claim: None,
            open: false,
            roster: None,
        }
    }

    fn ok() -> Fixed {
        Fixed {
            account: Ok(()),
            premium: Ok(()),
        }
    }

    /// BUILD-PLAN M2 check 1: every transition of SPEC 3.1, table-driven.
    #[test]
    fn every_state_transition_of_spec_3_1() {
        use LinkEvent as E;
        use LinkState as S;
        let ready = E::HellosExchanged(HelloOutcome::Ready);
        let update = E::HellosExchanged(HelloOutcome::UpdateNeeded {
            ours: "1".into(),
            theirs: "2".into(),
            message: String::new(),
        });
        let premium = E::HellosExchanged(HelloOutcome::PremiumNeeded {
            message: String::new(),
        });
        let refuse = E::HellosExchanged(HelloOutcome::Disconnect {
            code: 7,
            message: String::new(),
        });
        let table: Vec<(S, E, S)> = vec![
            (S::Connecting, E::Connected, S::Authenticating),
            (S::Authenticating, E::NoDirectPathYet, S::WaitingDirect),
            (S::WaitingDirect, E::DirectPathOpen, S::VersionCheck),
            (S::Authenticating, E::DirectPathOpen, S::VersionCheck),
            (S::VersionCheck, ready.clone(), S::Ready),
            (S::VersionCheck, update.clone(), S::UpdateNeeded),
            (S::VersionCheck, premium.clone(), S::PremiumNeeded),
            (S::VersionCheck, refuse.clone(), S::Closed),
            (S::PremiumNeeded, E::PremiumRenewed, S::Ready),
            (S::Ready, E::PremiumLapsed, S::PremiumNeeded),
            (S::UpdateNeeded, E::UpdateStarted, S::Updating),
            (S::Ready, E::GoodbyeSleeping, S::Asleep),
            (S::Asleep, E::Silence, S::Asleep),
            (S::Asleep, E::Connected, S::Authenticating),
            (S::Ready, E::Silence, S::Reconnecting),
            (S::Ready, E::Lost, S::Reconnecting),
            (S::Ready, E::GoodbyeOther, S::Reconnecting),
            (S::Reconnecting, E::Connected, S::Authenticating),
            (S::Ready, E::Unpaired, S::Closed),
            (S::Closed, E::Connected, S::Closed),
            (S::Ready, E::Dialling, S::Connecting),
            // Events that don't apply leave the state alone.
            (S::Ready, E::PremiumRenewed, S::Ready),
            (S::Connecting, ready, S::Connecting),
        ];
        for (from, ev, to) in table {
            assert_eq!(next(from, &ev), to, "{from:?} + {ev:?}");
        }
    }

    /// BUILD-PLAN M2 check 1: version mismatch → update needed.
    #[test]
    fn version_mismatch_gives_update_needed_in_plain_words() {
        let o = evaluate_hello(&hello("0.2.0"), &hello("0.2.1"), &[0; 32], "Omen 16", &ok());
        let HelloOutcome::UpdateNeeded { message, .. } = &o else {
            panic!("{o:?}")
        };
        assert!(
            message.contains("Omen 16 runs Evani.Link 0.2.1"),
            "{message}"
        );
        assert_eq!(o.state(), LinkState::UpdateNeeded);
    }

    /// BUILD-PLAN M2 check 1: Premium stub forced to "no" → Premium needed.
    #[test]
    fn premium_forced_off_gives_premium_needed() {
        let ent = Fixed {
            account: Ok(()),
            premium: Err("Evani.Link needs Evani Premium.".into()),
        };
        let o = evaluate_hello(&hello("0.2.0"), &hello("0.2.0"), &[0; 32], "B", &ent);
        assert_eq!(o.state(), LinkState::PremiumNeeded);
    }

    /// The version check comes first: both failing shows the version message.
    #[test]
    fn version_check_comes_before_premium() {
        let ent = Fixed {
            account: Ok(()),
            premium: Err("no".into()),
        };
        let o = evaluate_hello(&hello("0.2.0"), &hello("0.3.0"), &[0; 32], "B", &ent);
        assert_eq!(o.state(), LinkState::UpdateNeeded);
    }

    #[test]
    fn bad_account_proof_disconnects() {
        let ent = Fixed {
            account: Err("Sign in on B to link again.".into()),
            premium: Ok(()),
        };
        let o = evaluate_hello(&hello("0.2.0"), &hello("0.2.0"), &[0; 32], "B", &ent);
        assert!(
            matches!(o, HelloOutcome::Disconnect { code: 10, .. }),
            "{o:?}"
        );
    }

    #[test]
    fn protocol_mismatch_disconnects_first() {
        let mut theirs = hello("0.1.0");
        theirs.protocol = 1;
        let o = evaluate_hello(&hello("0.2.0"), &theirs, &[0; 32], "B", &ok());
        assert!(
            matches!(o, HelloOutcome::Disconnect { code, .. } if code == link_proto::close_code::PROTOCOL_MISMATCH)
        );
    }

    /// BUILD-PLAN M2 check 1: a JobOffer in either state is refused with the
    /// right reason; the allowed lists of SPEC 3.1 and 3.2 hold.
    #[test]
    fn job_offer_refused_in_update_needed_and_premium_needed() {
        assert_eq!(
            allowed(LinkState::UpdateNeeded, MsgClass::NewJob, false),
            Err(Refused::Decline(DeclineReason::VersionMismatch))
        );
        assert_eq!(
            allowed(LinkState::PremiumNeeded, MsgClass::NewJob, false),
            Err(Refused::Decline(DeclineReason::NotEntitled))
        );
        assert_eq!(allowed(LinkState::Ready, MsgClass::NewJob, false), Ok(()));
        for c in [
            MsgClass::Hello,
            MsgClass::Update,
            MsgClass::KeepAlive,
            MsgClass::Goodbye,
        ] {
            assert_eq!(allowed(LinkState::UpdateNeeded, c, false), Ok(()), "{c:?}");
        }
        for c in [
            MsgClass::Hello,
            MsgClass::Premium,
            MsgClass::KeepAlive,
            MsgClass::Goodbye,
        ] {
            assert_eq!(allowed(LinkState::PremiumNeeded, c, false), Ok(()), "{c:?}");
        }
        assert!(allowed(LinkState::UpdateNeeded, MsgClass::Report, false).is_err());
        assert!(allowed(LinkState::PremiumNeeded, MsgClass::Update, false).is_err());
        assert!(allowed(LinkState::PremiumNeeded, MsgClass::RunningJob, false).is_err());
        assert_eq!(
            allowed(LinkState::PremiumNeeded, MsgClass::RunningJob, true),
            Ok(())
        );
        assert!(allowed(LinkState::Reconnecting, MsgClass::Hello, false).is_err());
    }
}
