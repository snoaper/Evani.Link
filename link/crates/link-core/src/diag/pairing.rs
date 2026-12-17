//! First-time pairing (SPEC 2.2), over a direct link only.
//!
//! Computer A runs `pair`: it shows a short code and a ticket, and waits for
//! one attempt. Computer B runs `join` with A's ticket and the code typed from
//! A's screen. The ticket only says where A is; the code proves the person at
//! B can see A's screen. An introductions server, if one is set, may help the
//! two find each other, but nothing about pairing ever goes through it: every
//! pairing message waits for a direct path.
//!
//! On the connection, where Iroh's encrypted handshake has already proven both
//! device keys (step 1 of SPEC 3.1), B speaks first at every step:
//!
//! 1. **Direct path** required, whatever the "Direct only" setting says.
//! 2. **Version check first**: `PairVersion` both ways, versions only. If they
//!    differ, both refuse and nothing else is said.
//! 3. **The code**: SPAKE2, a password-authenticated key exchange, keyed by
//!    the code, with A's and B's device keys as the two identities; then each
//!    side proves it derived the same key (`PairConfirm`). This shows both
//!    sides hold the same code without sending it. Someone without the code
//!    gets one guess and learns nothing from a wrong one, and A takes one
//!    attempt per code, so the code cannot be found by trying. Because both
//!    device keys are part of the exchange, a go-between that passes the
//!    messages along between two real computers still fails.
//! 4. Only now, protected by the code: `Hello` both ways (name, system) and
//!    the Premium check (a stub until the account service exists).
//! 5. **Pin**: B saves A in its paired list and sends `PairDone`; A saves B
//!    and answers `PairDone`.
//!
//! The SPAKE2 crate is RustCrypto's `spake2` (MIT OR Apache-2.0), used as a
//! library. The pairing-code idea follows Magic Wormhole and pinning device
//! keys follows Syncthing, as ideas only; no code was taken from either.

use std::{path::Path, time::Duration};

use anyhow::{Context, anyhow, bail};
use iroh::{
    Endpoint, EndpointAddr, EndpointId,
    endpoint::{Connection, RecvStream, SendStream, VarInt},
};
use spake2::{Ed25519Group, Identity, Password, Spake2};

use crate::diag::{
    PROTOCOL_VERSION, close_code,
    code::PairCode,
    entitlement,
    link::{self, MSG_TIMEOUT, Options},
    path::{PathKind, PathMonitor, Refusal},
    trust::{self, TrustedDevice, fingerprint},
    wire::{Hello, Msg, compare_versions, read_msg, write_msg},
};

/// QUIC protocol name for pairing. Different from the link's, so a computer
/// waiting for a file never answers a pairing attempt, and the other way round.
pub const PAIR_ALPN: &[u8] = b"evani-link-pair/1";

/// How long a pairing code stays valid (SPEC 2.2: 10 minutes, one use).
pub const CODE_LIFETIME: Duration = Duration::from_secs(10 * 60);

/// Label that ties the derived keys to this protocol and nothing else.
const CONFIRM_CONTEXT: &str = "evani-link 2026-11 pairing v1 key confirmation";

/// Which side of pairing this computer is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Shows the code and waits (`pair`). SPAKE2 side A.
    Shows,
    /// Types the code and dials (`join`). SPAKE2 side B.
    Joins,
}

/// A finished pairing: the computer that was pinned, and the path used.
#[derive(Debug, Clone)]
pub struct Paired {
    pub device: TrustedDevice,
    pub path: PathKind,
}

/// The SPAKE2 start for one side. The device keys are the identities, so the
/// shared key belongs to exactly this pair of computers.
pub fn spake_start(
    role: Role,
    code: &PairCode,
    shows: &EndpointId,
    joins: &EndpointId,
) -> (Spake2<Ed25519Group>, Vec<u8>) {
    let password = Password::new(code.secret_bytes());
    let id_a = Identity::new(shows.as_bytes());
    let id_b = Identity::new(joins.as_bytes());
    match role {
        Role::Shows => Spake2::<Ed25519Group>::start_a(&password, &id_a, &id_b),
        Role::Joins => Spake2::<Ed25519Group>::start_b(&password, &id_a, &id_b),
    }
}

/// The two confirmation tags made from the shared key: (from the side that
/// shows the code, from the side that joins). Each side sends its own and
/// checks the other's.
pub fn confirm_tags(shared_key: &[u8]) -> (blake3::Hash, blake3::Hash) {
    let k = blake3::derive_key(CONFIRM_CONTEXT, shared_key);
    (
        blake3::keyed_hash(&k, b"shows the code"),
        blake3::keyed_hash(&k, b"joins with the code"),
    )
}

async fn recv(r: &mut RecvStream) -> anyhow::Result<Msg> {
    tokio::time::timeout(MSG_TIMEOUT, read_msg(r))
        .await
        .map_err(|_| anyhow!("the other computer stopped answering during pairing"))?
}

/// One message each way. The joining side writes first, the other reads first.
async fn swap(
    role: Role,
    send: &mut SendStream,
    recv_s: &mut RecvStream,
    ours: &Msg,
) -> anyhow::Result<Msg> {
    match role {
        Role::Joins => {
            write_msg(send, ours).await?;
            recv(recv_s).await
        }
        Role::Shows => {
            let theirs = recv(recv_s).await?;
            write_msg(send, ours).await?;
            Ok(theirs)
        }
    }
}

fn close(conn: &Connection, code: u32, reason: &[u8]) {
    conn.close(VarInt::from_u32(code), reason);
}

fn code_mismatch(role: Role) -> Refusal {
    Refusal::PairingFailed(match role {
        Role::Shows => "Pairing failed: the other computer did not have the right code. Nothing \
                        was paired, and this code is now used up. Start pairing again for a new \
                        code."
            .into(),
        Role::Joins => "Pairing failed: the code did not match the one shown on the other \
                        computer, or that computer is not the one you meant. Nothing was paired, \
                        and the code is now used up. Start pairing again on the other computer \
                        and type the new code."
            .into(),
    })
}

/// Steps 1 to 5 on an established connection.
async fn run(
    conn: &Connection,
    role: Role,
    opts: &Options,
    code: &PairCode,
    shows: EndpointId,
    joins: EndpointId,
    trust_file: &Path,
) -> anyhow::Result<Paired> {
    let peer = conn.remote_id();
    // 1. Direct only, always: pairing never goes through a relay. With an
    //    introductions server the connection may start on its relay; nothing
    //    about pairing is said until the path is direct.
    let mut direct_only = opts.clone();
    direct_only.allow_relay = false;
    let path = link::wait_for_direct(conn, &direct_only, "sent")
        .await?
        .path;
    let _monitor = PathMonitor::start(conn, false);
    let (mut send, mut recv_s) = match role {
        Role::Joins => conn.open_bi().await?,
        Role::Shows => tokio::time::timeout(MSG_TIMEOUT, conn.accept_bi())
            .await
            .map_err(|_| anyhow!("the other computer connected but sent nothing"))??,
    };

    // 2. Version check first, before anything about this computer is sent.
    let ours = Msg::PairVersion {
        protocol: PROTOCOL_VERSION,
        app_version: opts.app_version.clone(),
    };
    let Msg::PairVersion {
        protocol,
        app_version,
    } = swap(role, &mut send, &mut recv_s, &ours).await?
    else {
        bail!("the other computer sent something else than its version");
    };
    let check = compare_versions(
        (PROTOCOL_VERSION, &opts.app_version),
        (protocol, &app_version),
    );
    if let Some(msg) = check.message("the other computer") {
        if role == Role::Shows {
            // The joining side reads our version and closes; let it, then close too.
            let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;
        }
        close(conn, close_code::VERSION_MISMATCH, b"version_mismatch");
        return Err(Refusal::VersionMismatch(format!("{msg} Nothing was paired.")).into());
    }

    // 3. The code: SPAKE2 bound to both device keys, then key confirmation.
    let (state, our_msg) = spake_start(role, code, &shows, &joins);
    let Msg::PairKey { spake2: their_msg } = swap(
        role,
        &mut send,
        &mut recv_s,
        &Msg::PairKey { spake2: our_msg },
    )
    .await?
    else {
        bail!("the other computer did not follow the pairing steps");
    };
    let shared = state
        .finish(&their_msg)
        .map_err(|_| anyhow!("the other computer sent a damaged pairing message"))?;
    let (shows_tag, joins_tag) = confirm_tags(&shared);
    match role {
        Role::Joins => {
            write_msg(
                &mut send,
                &Msg::PairConfirm {
                    mac: *joins_tag.as_bytes(),
                },
            )
            .await?;
            let Msg::PairConfirm { mac } = recv(&mut recv_s).await? else {
                bail!("the other computer did not follow the pairing steps");
            };
            // blake3::Hash compares in constant time.
            if blake3::Hash::from_bytes(mac) != shows_tag {
                close(conn, close_code::PAIRING_FAILED, b"pairing_failed");
                return Err(code_mismatch(role).into());
            }
        }
        Role::Shows => {
            let Msg::PairConfirm { mac } = recv(&mut recv_s).await? else {
                bail!("the other computer did not follow the pairing steps");
            };
            if blake3::Hash::from_bytes(mac) != joins_tag {
                close(conn, close_code::PAIRING_FAILED, b"pairing_failed");
                return Err(code_mismatch(role).into());
            }
            write_msg(
                &mut send,
                &Msg::PairConfirm {
                    mac: *shows_tag.as_bytes(),
                },
            )
            .await?;
        }
    }

    // 4. Protected by the code now: who the other computer is, and Premium.
    let our_hello = Hello::local(&opts.app_version, &opts.device_name);
    let Msg::Hello(theirs) = swap(role, &mut send, &mut recv_s, &Msg::Hello(our_hello)).await?
    else {
        bail!("the other computer did not say who it is");
    };
    if !entitlement::premium_ok(&peer) {
        close(conn, close_code::ERROR, b"premium_needed");
        bail!(entitlement::PREMIUM_NEEDED);
    }
    let device = TrustedDevice {
        key: peer,
        name: trust::clean_name(&theirs.device_name),
        os: trust::clean_name(&theirs.os),
        arch: trust::clean_name(&theirs.arch),
        paired_at: trust::now_unix(),
    };

    // 5. Pin, joining side first; each says when it has saved the other.
    let save = |d: &TrustedDevice| {
        trust::pin_to_file(trust_file, d.clone()).with_context(|| {
            format!(
                "could not save the paired computer in {}",
                trust_file.display()
            )
        })
    };
    match role {
        Role::Joins => {
            save(&device)?;
            write_msg(&mut send, &Msg::PairDone).await?;
            match recv(&mut recv_s).await {
                Ok(Msg::PairDone) => {}
                _ => bail!(
                    "Pairing may be incomplete: this computer saved {} but did not hear that the \
                     other computer saved it too. If connections are refused, remove it from \
                     this computer's list and pair again.",
                    device.name
                ),
            }
            let _ = send.finish();
            close(conn, close_code::DONE, b"paired");
        }
        Role::Shows => {
            let Msg::PairDone = recv(&mut recv_s).await? else {
                bail!("the other computer did not finish pairing");
            };
            save(&device)?;
            write_msg(&mut send, &Msg::PairDone).await?;
            let _ = send.finish();
            // Let the joining side read our PairDone before the link closes.
            let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
            close(conn, close_code::DONE, b"paired");
        }
    }
    Ok(Paired { device, path })
}

/// Shows-the-code side: waits up to `valid_for` for one pairing attempt and
/// runs it. The code is used up by that attempt, whatever its outcome.
pub async fn offer(
    ep: &Endpoint,
    opts: &Options,
    code: &PairCode,
    valid_for: Duration,
    trust_file: &Path,
) -> anyhow::Result<Paired> {
    let deadline = tokio::time::Instant::now() + valid_for;
    let conn = loop {
        let incoming = match tokio::time::timeout_at(deadline, ep.accept()).await {
            Err(_) => {
                return Err(Refusal::PairingFailed(format!(
                    "Nobody joined within {} minutes, so the code has run out. Nothing was \
                     paired. Start pairing again for a new code.",
                    valid_for.as_secs() / 60
                ))
                .into());
            }
            Ok(None) => bail!("stopped waiting"),
            Ok(Some(i)) => i,
        };
        // A connection that does not get through the encrypted handshake (for
        // example one that wanted a file, not pairing) is not an attempt.
        match incoming.await {
            Ok(c) => break c,
            Err(e) => eprintln!("Ignored a connection that did not complete: {e}"),
        }
    };
    let joins = conn.remote_id();
    println!(
        "Pairing attempt from key {}. This code is now used up, whatever happens.",
        fingerprint(&joins)
    );
    match run(&conn, Role::Shows, opts, code, ep.id(), joins, trust_file).await {
        Ok(p) => Ok(p),
        Err(e) => Err(link::explain_peer_close(&conn, e).await),
    }
}

/// Joining side: dials the computer in the ticket and pairs with the code.
pub async fn join(
    ep: &Endpoint,
    target: EndpointAddr,
    opts: &Options,
    code: &PairCode,
    trust_file: &Path,
) -> anyhow::Result<Paired> {
    let shows = target.id;
    let conn = link::dial(ep, target, PAIR_ALPN, &opts.introductions).await?;
    match run(&conn, Role::Joins, opts, code, shows, ep.id(), trust_file).await {
        Ok(p) => Ok(p),
        Err(e) => Err(link::explain_peer_close(&conn, e).await),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    fn key(n: u8) -> EndpointId {
        SecretKey::from_bytes(&[n; 32]).public()
    }

    /// Runs SPAKE2 and the confirmation in memory: the code each side used, and
    /// which keys each side believes are A (shows) and B (joins).
    fn agree(
        code_a: &PairCode,
        a_view: (EndpointId, EndpointId),
        code_b: &PairCode,
        b_view: (EndpointId, EndpointId),
    ) -> bool {
        let (sa, ma) = spake_start(Role::Shows, code_a, &a_view.0, &a_view.1);
        let (sb, mb) = spake_start(Role::Joins, code_b, &b_view.0, &b_view.1);
        assert_eq!(ma.len(), 33);
        let ka = sa.finish(&mb).unwrap();
        let kb = sb.finish(&ma).unwrap();
        let (a_shows, a_joins) = confirm_tags(&ka);
        let (b_shows, b_joins) = confirm_tags(&kb);
        // Each side checks the tag the other one sent.
        let a_accepts_b = b_joins == a_joins;
        let b_accepts_a = a_shows == b_shows;
        a_accepts_b && b_accepts_a
    }

    #[test]
    fn same_code_and_same_computers_agree() {
        let code = PairCode::parse("4-amber-kite").unwrap();
        assert!(agree(&code, (key(1), key(2)), &code, (key(1), key(2))));
    }

    #[test]
    fn a_wrong_code_does_not_agree() {
        let code = PairCode::parse("4-amber-kite").unwrap();
        let wrong = PairCode::parse("5-amber-kite").unwrap();
        assert!(!agree(&code, (key(1), key(2)), &wrong, (key(1), key(2))));
    }

    #[test]
    fn a_go_between_that_passes_messages_along_does_not_agree() {
        // A go-between with key 9 sits between A (key 1) and B (key 2) and
        // passes each message on unchanged: A sees joiner 9, B sees shower 9.
        // Both real computers typed the right code, yet the keys in the
        // exchange differ, so they do not agree and nothing is pinned.
        let code = PairCode::parse("4-amber-kite").unwrap();
        assert!(!agree(&code, (key(1), key(9)), &code, (key(9), key(2))));
    }

    #[test]
    fn tags_differ_by_side_and_by_key() {
        let (s, j) = confirm_tags(&[1u8; 32]);
        assert_ne!(s, j);
        let (s2, _) = confirm_tags(&[2u8; 32]);
        assert_ne!(s, s2);
    }
}
