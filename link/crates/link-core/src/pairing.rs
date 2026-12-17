//! Pairing for the product (protocol 2, ALPN `evani-link-pair/2`; SPEC 2.2, BUILD-PLAN
//! M2 and 3.2 "Pairing across networks in 1.0").
//!
//! Computer A shows a short code ("Add my other computer"); the person types it on B
//! ("Join my other computer"). On the same network B finds A by local discovery with
//! the code alone: A advertises the code's **number** (its public part) and its key;
//! the two words stay secret and only feed SPAKE2. Across networks B also needs A's
//! ticket. There is no code-derived meeting point (BUILD-PLAN 8.1 note 1).
//!
//! The steps on the connection (B speaks first at every step), after Iroh's encrypted
//! handshake has proven both device keys:
//!
//! 1. **Direct path** required, whatever "Direct only" says: nothing about pairing is
//!    said until the path is direct.
//! 2. **Version first**: protocol and app version only. Different: both refuse.
//! 3. **The code**: SPAKE2 bound to both device keys, then key confirmation (copied
//!    from the spike's `pairing.rs`, unchanged in substance).
//! 4. **Hello** both ways, protected by the code: name, system, account proof and
//!    Premium claim. The proof must name the same account and this connection's key.
//! 5. **Confirmation on both screens** (SPEC 2.2 step 5): "Pair with Omen 16?" with the
//!    other computer's name and key fingerprint. Both Yes: each pins the other (joiner
//!    first) and says `Done`. Any No, or no answer within the code's lifetime: nothing
//!    is pinned.
//!
//! One attempt per code: the first connection that completes Iroh's handshake uses the
//! code up, whatever its outcome. The code lives 10 minutes.
//!
//! The SPAKE2 crate is RustCrypto's `spake2` (MIT OR Apache-2.0), used as a library.
//! The pairing-code idea follows Magic Wormhole and pinning device keys follows
//! Syncthing, as ideas only; no code was taken from either.

use std::{sync::Arc, time::Duration};

use anyhow::{anyhow, bail};
use iroh::{
    EndpointAddr, EndpointId,
    endpoint::{Connection, RecvStream, SendStream, VarInt},
};
use link_proto::{
    Hello, MAX_FRAME, PAIR_ALPN, PROTOCOL_VERSION, PairMsg, close_code,
    frame::{read_frame, write_frame},
};
use link_trust::{
    code::PairCode,
    paired::PairedDevice,
    trust::{clean_name, fingerprint, now_unix},
};
use n0_future::StreamExt;
use spake2::{Ed25519Group, Identity, Password, Spake2};
use tokio::sync::{mpsc, watch};

use crate::{
    discovery,
    handshake::Entitlement,
    node::Node,
    path::{self, PathKind, PathMonitor},
    scope::{self, Verdict},
};

/// How long a pairing code stays valid (SPEC 2.2: 10 minutes, one use).
pub const CODE_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// How long one pairing message may take.
const MSG_TIMEOUT: Duration = Duration::from_secs(30);
/// How long to wait for a direct path before giving up on this attempt.
const DIRECT_WAIT: Duration = Duration::from_secs(30);
/// How long the joiner looks for the code's computer on the local network.
const LOOK_FOR: Duration = Duration::from_secs(6);

/// Label that ties the derived keys to this protocol and nothing else.
const CONFIRM_CONTEXT: &str = "evani-link 2026-11 pairing v2 key confirmation";

/// Which side of pairing this computer is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Shows the code and waits. SPAKE2 side A.
    Shows,
    /// Types the code and dials. SPAKE2 side B.
    Joins,
}

/// Where a pairing is, for the API and the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// Showing the code, waiting for the other computer.
    Waiting,
    /// Looking for the other computer and connecting to it.
    Connecting,
    /// Both sides proved the code. Ask the person: "Pair with {name}?"
    Confirm {
        key: EndpointId,
        name: String,
        os: String,
        fingerprint: String,
    },
    /// This side said Yes; waiting for the other computer's answer.
    WaitingForOther {
        key: EndpointId,
        name: String,
        fingerprint: String,
    },
    /// Pinned on this computer.
    Paired(PairedDevice),
    /// Ended without pairing, with the reason in plain words.
    Failed(String),
    /// Cancelled on this computer.
    Cancelled,
}

impl Stage {
    pub fn is_finished(&self) -> bool {
        matches!(self, Stage::Paired(_) | Stage::Failed(_) | Stage::Cancelled)
    }
}

/// What pairing needs from the agent.
#[derive(Clone)]
pub struct Setup {
    /// This computer's `Hello` (with its account proof and Premium claim).
    pub hello: Hello,
    /// Checks the other side's account proof and Premium claim.
    pub ent: Arc<dyn Entitlement>,
    /// Pins the other computer (writes the sealed paired list). Called only after
    /// both people said Yes.
    pub pin: Arc<dyn Fn(PairedDevice) -> anyhow::Result<()> + Send + Sync>,
    /// Answer "Yes" on this screen without asking (tests and the CLI's `--yes`).
    pub auto_confirm: bool,
    /// How long the code lives.
    pub lifetime: Duration,
}

impl std::fmt::Debug for Setup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Setup")
            .field("device_name", &self.hello.device_name)
            .field("auto_confirm", &self.auto_confirm)
            .finish()
    }
}

/// A running pairing.
#[derive(Debug)]
pub struct Pairing {
    stage: watch::Receiver<Stage>,
    answer: mpsc::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl Pairing {
    pub fn stage(&self) -> Stage {
        self.stage.borrow().clone()
    }

    /// A receiver that sees every stage change.
    pub fn watch(&self) -> watch::Receiver<Stage> {
        self.stage.clone()
    }

    /// The person said Yes to "Pair with …?".
    pub async fn confirm(&self) {
        let _ = self.answer.send(true).await;
    }

    /// The person said No.
    pub async fn reject(&self) {
        let _ = self.answer.send(false).await;
    }

    /// A sender for the person's answer, usable without holding this handle.
    pub fn answer_sender(&self) -> mpsc::Sender<bool> {
        self.answer.clone()
    }

    /// Stops the pairing at once; nothing is pinned unless it already was.
    pub fn cancel(&self) -> Stage {
        let now = self.stage();
        if !now.is_finished() {
            self.task.abort();
            return Stage::Cancelled;
        }
        now
    }

    /// Waits until the pairing ends.
    pub async fn finished(&mut self) -> Stage {
        loop {
            let s = self.stage.borrow_and_update().clone();
            if s.is_finished() {
                return s;
            }
            if self.stage.changed().await.is_err() {
                let s = self.stage.borrow().clone();
                return if s.is_finished() { s } else { Stage::Cancelled };
            }
        }
    }
}

impl Drop for Pairing {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// "Add my other computer": shows `code`, advertises its number on the local
/// network, and waits for one attempt.
pub fn offer(node: &Node, code: PairCode, setup: Setup) -> Pairing {
    let (stage_tx, stage_rx) = watch::channel(Stage::Waiting);
    let (answer_tx, answer_rx) = mpsc::channel(4);
    let node = node.clone();
    let task = tokio::spawn(async move {
        let (in_tx, mut in_rx) = mpsc::channel::<Connection>(4);
        node.set_pairing_inbox(Some(in_tx));
        // Local discovery is best effort: the ticket still works without it.
        let advert = discovery::PairAdvert::start(&node, code.number())
            .inspect_err(|e| tracing::info!("pairing offer not advertised locally: {e:#}"))
            .ok();
        let first = tokio::time::timeout(setup.lifetime, in_rx.recv()).await;
        // One attempt per code: stop taking connections at once.
        node.set_pairing_inbox(None);
        drop(advert);
        let result = match first {
            Err(_) => Err(anyhow!(
                "Nobody joined within {} minutes, so the code has run out. Nothing was paired. \
                 Start again for a new code.",
                setup.lifetime.as_secs().div_ceil(60)
            )),
            Ok(None) => Err(anyhow!("Pairing stopped.")),
            Ok(Some(conn)) => {
                let _ = stage_tx.send(Stage::Connecting);
                let joins = conn.remote_id();
                tracing::info!(
                    "pairing attempt from key {}; the code is now used up",
                    fingerprint(&joins)
                );
                let r = run(
                    &node,
                    &conn,
                    Role::Shows,
                    &code,
                    node.id(),
                    joins,
                    &setup,
                    &stage_tx,
                    answer_rx,
                )
                .await;
                explain(&conn, r).await
            }
        };
        finish(&stage_tx, result);
    });
    Pairing {
        stage: stage_rx,
        answer: answer_tx,
        task,
    }
}

/// "Join my other computer": finds the computer showing `code` (on this network,
/// or at `ticket`) and pairs with it.
pub fn join(node: &Node, code: PairCode, ticket: Option<EndpointAddr>, setup: Setup) -> Pairing {
    let (stage_tx, stage_rx) = watch::channel(Stage::Connecting);
    let (answer_tx, answer_rx) = mpsc::channel(4);
    let node = node.clone();
    let task = tokio::spawn(async move {
        let result = async {
            let target = match ticket {
                Some(t) => t,
                None => find_on_this_network(&node, code.number()).await?,
            };
            if target.id == node.id() {
                bail!("That code is shown on this computer. Type it on your other computer.");
            }
            let shows = target.id;
            let conn = dial(&node, target).await?;
            let r = run(
                &node,
                &conn,
                Role::Joins,
                &code,
                shows,
                node.id(),
                &setup,
                &stage_tx,
                answer_rx,
            )
            .await;
            explain(&conn, r).await
        }
        .await;
        finish(&stage_tx, result);
    });
    Pairing {
        stage: stage_rx,
        answer: answer_tx,
        task,
    }
}

fn finish(stage: &watch::Sender<Stage>, result: anyhow::Result<PairedDevice>) {
    let _ = stage.send(match result {
        Ok(d) => Stage::Paired(d),
        Err(e) => Stage::Failed(plain(&e)),
    });
}

/// The plain sentence of an error (the first line of its chain).
fn plain(e: &anyhow::Error) -> String {
    e.to_string()
}

async fn find_on_this_network(node: &Node, number: u8) -> anyhow::Result<EndpointAddr> {
    let found = discovery::find_pair_offers(number, LOOK_FOR).await?;
    let me = node.id();
    let mut others = found.into_iter().filter(|(k, _)| *k != me);
    match (others.next(), others.next()) {
        (Some((key, addrs)), None) => {
            let mut a = EndpointAddr::new(key);
            for sa in addrs {
                a = a.with_ip_addr(sa);
            }
            Ok(a)
        }
        (Some(_), Some(_)) => bail!(
            "Two computers on this network show a code with that number. Paste the ticket from \
             the computer you mean as well."
        ),
        (None, _) => bail!(
            "Couldn't find a computer showing that code on this network. Check the code, or if \
             the other computer is on another network, paste its ticket as well."
        ),
    }
}

/// "Same network only": keeps only the ticket's addresses on this computer's own
/// networks and drops its relay; refuses when none is left.
pub fn local_target(node: &Node, target: EndpointAddr) -> anyhow::Result<EndpointAddr> {
    let guard = node.scope_guard();
    if !guard.is_local() {
        return Ok(target);
    }
    let mut out = EndpointAddr::new(target.id);
    for a in target.ip_addrs() {
        if guard.allows_addr(a) {
            out = out.with_ip_addr(*a);
        }
    }
    if out.ip_addrs().next().is_none() {
        bail!(scope::PAIRING_NOT_ON_THIS_NETWORK);
    }
    Ok(out)
}

async fn dial(node: &Node, target: EndpointAddr) -> anyhow::Result<Connection> {
    let mut target = local_target(node, target)?;
    if !node.scope_guard().is_local()
        && let crate::intro::Introductions::Own(url) = &node.config().introductions
        && target.relay_urls().next().is_none()
    {
        target = target.with_relay_url(url.clone());
    }
    match tokio::time::timeout(
        Duration::from_secs(30),
        node.endpoint().connect(target, PAIR_ALPN),
    )
    .await
    {
        Ok(Ok(c)) => Ok(c),
        Ok(Err(e)) => {
            tracing::info!("pairing dial failed: {e:#}");
            bail!(
                "Couldn't reach the other computer. Check that it still shows the code and that \
                 both computers are on and connected."
            )
        }
        Err(_) => bail!(
            "The other computer did not answer. Check that it still shows the code and that \
             both computers are on and connected."
        ),
    }
}

/// When the other side closed the connection with a reason, say that instead of
/// the local error ("the code did not match", "different version").
async fn explain(
    conn: &Connection,
    r: anyhow::Result<PairedDevice>,
) -> anyhow::Result<PairedDevice> {
    let Err(e) = r else { return r };
    if let Some(iroh::endpoint::ConnectionError::ApplicationClosed(c)) = conn.close_reason() {
        let code = c.error_code;
        if code == VarInt::from_u32(close_code::PAIRING_FAILED)
            && c.reason.as_ref() == b"code_mismatch"
        {
            bail!(
                "Pairing failed: the code did not match the one on the other computer. Nothing \
                 was paired, and the code is now used up. Start again for a new code."
            );
        }
        if code == VarInt::from_u32(close_code::PAIRING_FAILED) && c.reason.as_ref() == b"declined"
        {
            bail!("The other computer said No. Nothing was paired.");
        }
        if code == VarInt::from_u32(close_code::NOT_ON_THIS_NETWORK) {
            bail!("{} Nothing was paired.", scope::PEER_SAME_NETWORK_ONLY);
        }
        if code == VarInt::from_u32(close_code::VERSION_MISMATCH) {
            bail!(
                "The other computer runs a different version of Evani.Link. Update both to the \
                 same version, then pair. Nothing was paired."
            );
        }
    }
    Err(e)
}

/// The SPAKE2 start for one side. The device keys are the identities, so the shared
/// key belongs to exactly this pair of computers.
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

/// The two confirmation tags made from the shared key: (from the side that shows
/// the code, from the side that joins).
pub fn confirm_tags(shared_key: &[u8]) -> (blake3::Hash, blake3::Hash) {
    let k = blake3::derive_key(CONFIRM_CONTEXT, shared_key);
    (
        blake3::keyed_hash(&k, b"shows the code"),
        blake3::keyed_hash(&k, b"joins with the code"),
    )
}

async fn recv(r: &mut RecvStream) -> anyhow::Result<PairMsg> {
    match tokio::time::timeout(MSG_TIMEOUT, read_frame::<_, PairMsg>(r, MAX_FRAME)).await {
        Ok(Ok(m)) => Ok(m),
        Ok(Err(_)) => bail!("The other computer stopped pairing. Nothing was paired."),
        Err(_) => bail!("The other computer stopped answering during pairing. Nothing was paired."),
    }
}

async fn send(s: &mut SendStream, m: &PairMsg) -> anyhow::Result<()> {
    write_frame(s, m, MAX_FRAME)
        .await
        .map_err(|_| anyhow!("The connection to the other computer dropped during pairing."))
}

/// One message each way: the joining side writes first, the other reads first.
async fn swap(
    role: Role,
    s: &mut SendStream,
    r: &mut RecvStream,
    ours: &PairMsg,
) -> anyhow::Result<PairMsg> {
    match role {
        Role::Joins => {
            send(s, ours).await?;
            recv(r).await
        }
        Role::Shows => {
            let theirs = recv(r).await?;
            send(s, ours).await?;
            Ok(theirs)
        }
    }
}

fn close(conn: &Connection, code: u32, reason: &[u8]) {
    conn.close(VarInt::from_u32(code), reason);
}

/// Waits until the selected path is direct. Pairing never goes through a relay,
/// and with "Same network only" never leaves the home network: a path off it is
/// refused at once, on both sides.
async fn wait_direct(node: &Node, conn: &Connection) -> anyhow::Result<PathKind> {
    let guard = node.scope_guard();
    let off_network = |k: &PathKind| match guard.verdict(k) {
        Verdict::Refused(off) => {
            tracing::info!(
                "Same network only: pairing refused ({}). {}",
                off.words(),
                guard.explain(k, path::selected_local_ip(conn))
            );
            true
        }
        _ => false,
    };
    let refuse = || {
        close(
            conn,
            close_code::NOT_ON_THIS_NETWORK,
            b"not_on_this_network",
        );
        anyhow!(scope::PAIRING_NOT_ON_THIS_NETWORK)
    };
    let k = path::selected(conn);
    if off_network(&k) {
        return Err(refuse());
    }
    if k.is_direct() {
        return Ok(k);
    }
    let mut stream = conn.paths_stream();
    let fut = async {
        while let Some(list) = stream.next().await {
            let k = path::selected_in(&list);
            if off_network(&k) {
                return Err(());
            }
            if k.is_direct() {
                return Ok(Some(k));
            }
        }
        Ok(None)
    };
    match tokio::time::timeout(DIRECT_WAIT, fut).await {
        Ok(Err(())) => Err(refuse()),
        Ok(Ok(Some(k))) => Ok(k),
        _ => {
            close(conn, close_code::NO_DIRECT_PATH, b"no_direct_path");
            bail!(
                "The two computers found each other but could not connect directly, and pairing \
                 needs a direct connection. Put both on the same network and try again. Nothing \
                 was paired."
            )
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run(
    node: &Node,
    conn: &Connection,
    role: Role,
    code: &PairCode,
    shows: EndpointId,
    joins: EndpointId,
    setup: &Setup,
    stage: &watch::Sender<Stage>,
    mut answers: mpsc::Receiver<bool>,
) -> anyhow::Result<PairedDevice> {
    let peer = conn.remote_id();
    // 1. Direct only.
    let direct = wait_direct(node, conn).await?;
    let _monitor = PathMonitor::start_guarded(conn, false, Some(node.scope_guard().clone()));
    let (mut s, mut r) = match role {
        Role::Joins => conn
            .open_bi()
            .await
            .map_err(|_| anyhow!("The connection to the other computer dropped."))?,
        Role::Shows => tokio::time::timeout(MSG_TIMEOUT, conn.accept_bi())
            .await
            .map_err(|_| anyhow!("The other computer connected but sent nothing."))?
            .map_err(|_| anyhow!("The connection to the other computer dropped."))?,
    };

    // 2. Version first, before anything about this computer is said.
    let ours = PairMsg::Version {
        protocol: PROTOCOL_VERSION,
        app_version: setup.hello.app_version.clone(),
    };
    let PairMsg::Version {
        protocol,
        app_version,
    } = swap(role, &mut s, &mut r, &ours).await?
    else {
        bail!("The other computer did not follow the pairing steps. Nothing was paired.");
    };
    if protocol != PROTOCOL_VERSION || app_version != setup.hello.app_version {
        if role == Role::Shows {
            let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
        }
        close(conn, close_code::VERSION_MISMATCH, b"version_mismatch");
        bail!(
            "The other computer runs Evani.Link {app_version} and this one runs {}. Update both \
             to the same version, then pair. Nothing was paired.",
            setup.hello.app_version
        );
    }

    // 3. The code: SPAKE2 bound to both device keys, then key confirmation.
    let (state, our_key) = spake_start(role, code, &shows, &joins);
    let PairMsg::Key { spake2: their_key } =
        swap(role, &mut s, &mut r, &PairMsg::Key { spake2: our_key }).await?
    else {
        bail!("The other computer did not follow the pairing steps. Nothing was paired.");
    };
    let shared = state
        .finish(&their_key)
        .map_err(|_| anyhow!("The other computer sent a damaged pairing message."))?;
    let (shows_tag, joins_tag) = confirm_tags(&shared);
    let (mine, expect) = match role {
        Role::Shows => (shows_tag, joins_tag),
        Role::Joins => (joins_tag, shows_tag),
    };
    let mismatch = || {
        close(conn, close_code::PAIRING_FAILED, b"code_mismatch");
        anyhow!(match role {
            Role::Shows =>
                "Pairing failed: the other computer did not have the right code. Nothing \
                            was paired, and this code is now used up. Start again for a new code.",
            Role::Joins =>
                "Pairing failed: the code did not match the one on the other computer. \
                            Nothing was paired, and the code is now used up. Start again on the \
                            other computer and type the new code.",
        })
    };
    match role {
        Role::Joins => {
            send(
                &mut s,
                &PairMsg::Confirm {
                    mac: *mine.as_bytes(),
                },
            )
            .await?;
            let PairMsg::Confirm { mac } = recv(&mut r).await? else {
                return Err(mismatch());
            };
            // blake3::Hash compares in constant time.
            if blake3::Hash::from_bytes(mac) != expect {
                return Err(mismatch());
            }
        }
        Role::Shows => {
            let PairMsg::Confirm { mac } = recv(&mut r).await? else {
                return Err(mismatch());
            };
            if blake3::Hash::from_bytes(mac) != expect {
                return Err(mismatch());
            }
            send(
                &mut s,
                &PairMsg::Confirm {
                    mac: *mine.as_bytes(),
                },
            )
            .await?;
        }
    }

    // 4. Hello, protected by the code: who the other computer is, its account, Premium.
    let PairMsg::Hello(theirs) =
        swap(role, &mut s, &mut r, &PairMsg::Hello(setup.hello.clone())).await?
    else {
        bail!("The other computer did not say who it is. Nothing was paired.");
    };
    if let Err(why) = setup
        .ent
        .check_account(theirs.account_proof.as_ref(), peer.as_bytes())
    {
        close(conn, close_code::ACCOUNT, b"account");
        bail!("Not paired: {why}");
    }
    if let Err(why) = setup.ent.check_premium(theirs.premium_claim.as_ref()) {
        close(conn, close_code::ERROR, b"premium_needed");
        bail!("Not paired: {why} Pairing needs Premium on both computers.");
    }
    let device = PairedDevice {
        key: peer.to_string(),
        name: clean_name(&theirs.device_name),
        os: clean_name(&theirs.os),
        arch: clean_name(&theirs.arch),
        paired_at: now_unix(),
        account: theirs.account_proof.as_ref().map(|p| p.account.clone()),
    };

    // 5. "Pair with Omen 16?" on both screens.
    let fp = fingerprint(&peer);
    let yes = if setup.auto_confirm {
        true
    } else {
        let _ = stage.send(Stage::Confirm {
            key: peer,
            name: device.name.clone(),
            os: device.os.clone(),
            fingerprint: fp.clone(),
        });
        match tokio::time::timeout(setup.lifetime, answers.recv()).await {
            Ok(Some(a)) => a,
            _ => false,
        }
    };
    if yes {
        let _ = stage.send(Stage::WaitingForOther {
            key: peer,
            name: device.name.clone(),
            fingerprint: fp,
        });
    }
    // The other person may take a while to answer: allow the code's lifetime.
    let theirs_yes = {
        let ours = PairMsg::Answer { accept: yes };
        let exchange = async {
            match role {
                Role::Joins => {
                    send(&mut s, &ours).await?;
                    read_frame::<_, PairMsg>(&mut r, MAX_FRAME)
                        .await
                        .map_err(|_| anyhow!("The other computer stopped pairing."))
                }
                Role::Shows => {
                    let t = read_frame::<_, PairMsg>(&mut r, MAX_FRAME)
                        .await
                        .map_err(|_| anyhow!("The other computer stopped pairing."))?;
                    send(&mut s, &ours).await?;
                    Ok(t)
                }
            }
        };
        match tokio::time::timeout(setup.lifetime, exchange).await {
            Ok(Ok(PairMsg::Answer { accept })) => accept,
            Ok(Ok(_)) => false,
            Ok(Err(e)) => return Err(e),
            Err(_) => bail!("The other computer did not answer in time. Nothing was paired."),
        }
    };
    if !yes {
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        close(conn, close_code::PAIRING_FAILED, b"declined");
        bail!("You said No. Nothing was paired.");
    }
    if !theirs_yes {
        close(conn, close_code::PAIRING_FAILED, b"declined");
        bail!("The other computer said No. Nothing was paired.");
    }

    // 6. Pin, joining side first; each says when it has saved the other. The direct
    // address this pairing used is remembered first, so the link can start at once
    // even with no introductions server and no local discovery.
    if let PathKind::Direct(sa) = &direct {
        node.remembered().remember(&peer.to_string(), *sa);
    }
    match role {
        Role::Joins => {
            (setup.pin)(device.clone())?;
            send(&mut s, &PairMsg::Done).await?;
            match recv(&mut r).await {
                Ok(PairMsg::Done) => {}
                _ => bail!(
                    "Pairing may be incomplete: this computer saved {} but did not hear that the \
                     other computer saved it too. If the two don't connect, remove it here and \
                     pair again.",
                    device.name
                ),
            }
            let _ = s.finish();
            close(conn, close_code::DONE, b"paired");
        }
        Role::Shows => {
            let PairMsg::Done = recv(&mut r).await? else {
                bail!("The other computer did not finish pairing. Nothing was paired.");
            };
            (setup.pin)(device.clone())?;
            send(&mut s, &PairMsg::Done).await?;
            let _ = s.finish();
            let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
            close(conn, close_code::DONE, b"paired");
        }
    }
    Ok(device)
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    fn key(n: u8) -> EndpointId {
        SecretKey::from_bytes(&[n; 32]).public()
    }

    fn agree(
        code_a: &PairCode,
        a_view: (EndpointId, EndpointId),
        code_b: &PairCode,
        b_view: (EndpointId, EndpointId),
    ) -> bool {
        let (sa, ma) = spake_start(Role::Shows, code_a, &a_view.0, &a_view.1);
        let (sb, mb) = spake_start(Role::Joins, code_b, &b_view.0, &b_view.1);
        let ka = sa.finish(&mb).unwrap();
        let kb = sb.finish(&ma).unwrap();
        let (a_shows, a_joins) = confirm_tags(&ka);
        let (b_shows, b_joins) = confirm_tags(&kb);
        b_joins == a_joins && a_shows == b_shows
    }

    #[test]
    fn same_code_and_same_computers_agree() {
        let code = PairCode::parse("4-amber-kite").unwrap();
        assert!(agree(&code, (key(1), key(2)), &code, (key(1), key(2))));
    }

    #[test]
    fn a_wrong_code_does_not_agree() {
        let code = PairCode::parse("4-amber-kite").unwrap();
        let wrong = PairCode::parse("4-amber-wolf").unwrap();
        assert!(!agree(&code, (key(1), key(2)), &wrong, (key(1), key(2))));
    }

    #[test]
    fn a_go_between_does_not_agree() {
        let code = PairCode::parse("4-amber-kite").unwrap();
        assert!(!agree(&code, (key(1), key(9)), &code, (key(9), key(2))));
    }

    #[test]
    fn protocol_2_tags_differ_from_protocol_1() {
        let k = [5u8; 32];
        let (s2, _) = confirm_tags(&k);
        let (s1, _) = crate::diag::pairing::confirm_tags(&k);
        assert_ne!(
            s1, s2,
            "a protocol 1 confirmation must never pass protocol 2"
        );
    }
}
