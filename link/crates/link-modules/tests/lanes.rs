//! Each instance takes its work on a lane of its own, and its fault wall is scoped as
//! tightly as it can be.
//!
//! 1. A module that is slow to hear a link change (800 ms) holds up no other module
//!    (the case the first review's probe showed holding up the next module by 800 ms).
//! 2. A module that is stuck holds up only itself, and gets its own work in order once
//!    it answers again; streams for the others are answered meanwhile.
//! 3. Jobs hear a link change before the agent goes on ([`link_modules::Heard`]), and a
//!    jobs module that is off doesn't hold that up.
//! 4. A panic in a task serving one paired computer ends that computer's sessions of
//!    the instance only: another computer's session on the same instance keeps running,
//!    and the instance never stops. A task that serves no computer still stops it.
//! 5. The restart pause grows with faults in a row and goes back to the shortest after
//!    a healthy while.
//! 6. A failed instance ends its sessions with the computers it served (and only those)
//!    through the module's `stop_peer`, on each computer's lane.
//! 7. A stream that waited on a lane while its instance was switched off is refused
//!    with the link's "error" code, not dropped.
//! 8. A full lane keeps the newest link change (it replaces the older ones waiting) and
//!    turns away only messages past its limit.
//! 9. A fault in a task serving one computer ends that computer's sessions on its lane,
//!    right after the piece of its work in hand: a session that piece starts meanwhile
//!    ends too.
//! 10. A failed instance ends the sessions of a computer it served whose link has
//!     moved to the other transport since.

mod support;

use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    EndpointId,
    endpoint::{RecvStream, SendStream},
};
use link_core::node::PeerStatus;
use link_modules::{
    Ctx, FeatureModule, Health, Links, MAX_QUEUED, ModuleId, ModuleSet, RestartPlan, TransportKind,
};
use link_proto::{StreamKind, close_code};
use support::*;

/// A gate a module waits at until the test opens it.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn wait(&self) {
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.cv.wait(open).unwrap();
        }
    }

    fn open(&self) {
        *self.open.lock().unwrap() = true;
        self.cv.notify_all();
    }
}

/// A module for these tests: records the link changes it hears (by their `attempt`,
/// which the tests number) and the computers it was told to stop, and can be made slow
/// or stuck at its first link change. It answers every two-way stream with [`ACK`].
struct Probe {
    id: ModuleId,
    heard: Mutex<Vec<(u32, Instant)>>,
    messages: AtomicUsize,
    slow: Option<Duration>,
    stuck: Option<Arc<Gate>>,
    stuck_once: AtomicBool,
    stopped: Mutex<Vec<EndpointId>>,
}

impl Probe {
    fn new(id: ModuleId) -> Probe {
        Probe {
            id,
            heard: Mutex::default(),
            messages: AtomicUsize::new(0),
            slow: None,
            stuck: None,
            stuck_once: AtomicBool::new(false),
            stopped: Mutex::default(),
        }
    }

    fn heard(&self) -> Vec<u32> {
        self.heard.lock().unwrap().iter().map(|(n, _)| *n).collect()
    }

    fn first_heard_at(&self) -> Option<Instant> {
        self.heard.lock().unwrap().first().map(|(_, t)| *t)
    }

    fn stopped(&self) -> Vec<EndpointId> {
        self.stopped.lock().unwrap().clone()
    }
}

impl FeatureModule for Probe {
    fn id(&self) -> ModuleId {
        self.id
    }

    fn on_peer(&self, _ctx: &Ctx, st: &PeerStatus) {
        if let Some(d) = self.slow {
            // Blocking, as a module must not: only its own lane waits.
            std::thread::sleep(d);
        }
        if let Some(g) = &self.stuck
            && !self.stuck_once.swap(true, Ordering::SeqCst)
        {
            g.wait();
        }
        self.heard
            .lock()
            .unwrap()
            .push((st.attempt, Instant::now()));
    }

    fn on_stream(
        &self,
        _ctx: &Ctx,
        _peer: EndpointId,
        _kind: StreamKind,
        mut send: SendStream,
        _recv: RecvStream,
    ) {
        tokio::spawn(async move {
            let _ = send.write_all(&[ACK]).await;
            let _ = send.finish();
            let _ = send.stopped().await;
        });
    }

    fn on_message(&self, _ctx: &Ctx, _peer: EndpointId, _msg: &link_proto::Msg) {
        self.messages.fetch_add(1, Ordering::SeqCst);
    }

    fn stop_peer(&self, _ctx: &Ctx, peer: EndpointId) {
        self.stopped.lock().unwrap().push(peer);
    }
}

/// A module of `id` that `Arc`s can be kept of: the set takes the trait object.
fn probe(id: ModuleId) -> Arc<Probe> {
    Arc::new(Probe::new(id))
}

fn set_of(rig: &Rig, modules: &[Arc<Probe>]) -> Arc<ModuleSet> {
    let set = ModuleSet::new(
        Links::new(rig.hub.clone()),
        modules
            .iter()
            .map(|m| m.clone() as Arc<dyn FeatureModule>)
            .collect(),
    );
    set.start();
    set
}

/// B's link as the hub sees it, numbered `n` (in its `attempt`).
fn change(rig: &Rig, i: usize, n: u32) -> PeerStatus {
    let mut st = rig.hub.peer(&rig.others[i].id()).expect("linked");
    st.attempt = n;
    st
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_slow_module_holds_up_no_other_module() {
    let rig = Rig::new("lanes-slow", &[TransportKind::Local]).await;
    let mut slow = Probe::new(ModuleId::Input);
    slow.slow = Some(Duration::from_millis(800));
    let slow = Arc::new(slow);
    let late = probe(ModuleId::Screen);
    let set = set_of(&rig, &[slow.clone(), late.clone()]);

    let t0 = Instant::now();
    set.on_peer(&change(&rig, 0, 1));
    assert!(
        t0.elapsed() < Duration::from_millis(200),
        "handing a link change over waits for no module ({:?})",
        t0.elapsed()
    );
    until("the screen module heard it", || !late.heard().is_empty()).await;
    let late_at = late.first_heard_at().unwrap().duration_since(t0);
    assert!(
        late_at < Duration::from_millis(400),
        "the screen module heard the change {late_at:?} after it was sent, not after the \
         slow module's 800 ms"
    );
    until("the slow module heard it too", || !slow.heard().is_empty()).await;
    assert!(slow.first_heard_at().unwrap().duration_since(t0) >= Duration::from_millis(800));
    set.stop();
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stuck_module_holds_up_only_itself_and_keeps_its_order() {
    let rig = Rig::new("lanes-stuck", &[TransportKind::Local]).await;
    let gate = Arc::new(Gate::default());
    let mut stuck = Probe::new(ModuleId::Input);
    stuck.stuck = Some(gate.clone());
    let stuck = Arc::new(stuck);
    let other = probe(ModuleId::ProjectSync);
    let set = set_of(&rig, &[stuck.clone(), other.clone()]);
    set.install();
    let (b, hub) = (&rig.others[0], rig.hub.id());

    for n in 1..=5 {
        set.on_peer(&change(&rig, 0, n));
    }
    until("the other module heard all five, in order", || {
        other.heard() == vec![1, 2, 3, 4, 5]
    })
    .await;
    // Its streams are answered while the stuck module waits.
    assert_eq!(ask(b, &hub, StreamKind::App, b"p").await, Answer::Ack);
    let inst = set
        .instance(ModuleId::Input, TransportKind::Local)
        .unwrap()
        .clone();
    assert!(stuck.heard().is_empty(), "the stuck module is still stuck");
    assert_eq!(inst.queued(), 4, "its other four changes wait on its lane");
    assert_eq!(inst.busy().map(|(what, _)| what), Some("a link change"));
    assert!(inst.health().is_running(), "stuck is not failed");

    gate.open();
    until("the stuck module caught up, in order", || {
        stuck.heard() == vec![1, 2, 3, 4, 5]
    })
    .await;
    assert_eq!(inst.queued(), 0);
    set.stop();
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn jobs_hear_a_link_change_before_the_agent_goes_on() {
    let rig = Rig::new("lanes-heard", &[TransportKind::Local]).await;
    let mut jobs = Probe::new(ModuleId::Jobs);
    jobs.slow = Some(Duration::from_millis(300));
    let jobs = Arc::new(jobs);
    let set = set_of(&rig, std::slice::from_ref(&jobs));

    let t0 = Instant::now();
    let heard = set.on_peer_where(&change(&rig, 0, 7), |m| m == ModuleId::Jobs);
    heard.wait().await;
    assert_eq!(jobs.heard(), vec![7], "done only once jobs had it");
    assert!(t0.elapsed() >= Duration::from_millis(300));

    // Jobs switched off on that transport: nothing to wait for.
    set.set_enabled(ModuleId::Jobs, TransportKind::Local, false);
    let mut heard = set.on_peer_where(&change(&rig, 0, 8), |m| m == ModuleId::Jobs);
    tokio::time::timeout(Duration::from_secs(2), async {
        while !heard.done() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("done at once while jobs is off");
    assert_eq!(jobs.heard(), vec![7]);
    set.stop();
    rig.shutdown().await;
}

/// Ends a flag when dropped (its task ended).
struct DropFlag(Arc<AtomicBool>);
impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Starts a long session for `peer` on `inst`: the flag it returns is set when the
/// session ends.
fn long_session(inst: &link_modules::Instance, peer: Option<EndpointId>) -> Arc<AtomicBool> {
    let ended = Arc::new(AtomicBool::new(false));
    let flag = DropFlag(ended.clone());
    inst.call_for(peer, "a test", |_m, ctx| {
        ctx.spawn("a long session", async move {
            let _flag = flag;
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Ok(())
        })
    })
    .expect("the instance takes it");
    ended
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fault_in_one_computers_task_ends_only_that_computers_sessions() {
    let rig = Rig::new("lanes-scope", &[TransportKind::Local, TransportKind::Local]).await;
    let (b, d) = (rig.others[0].id(), rig.others[1].id());
    let sync = probe(ModuleId::ProjectSync);
    let set = set_of(&rig, std::slice::from_ref(&sync));
    let inst = set
        .instance(ModuleId::ProjectSync, TransportKind::Local)
        .unwrap()
        .clone();

    let b_other = long_session(&inst, Some(b));
    let d_session = long_session(&inst, Some(d));
    let shared = long_session(&inst, None);
    // One of B's tasks faults.
    inst.call_for(Some(b), "a test", |_m, ctx| {
        ctx.spawn("a faulty session", async {
            panic!("forced fault in B's session")
        })
    });
    until("B's other session ended", || b_other.load(Ordering::SeqCst)).await;
    until("the module was told to end B's sessions", || {
        sync.stopped() == vec![b]
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !d_session.load(Ordering::SeqCst),
        "D's session keeps running"
    );
    assert!(
        !shared.load(Ordering::SeqCst),
        "a session for no computer keeps running"
    );
    assert!(inst.health().is_running(), "{:?}", inst.health());
    assert_eq!((inst.faults(), inst.session_faults()), (0, 1));
    assert_eq!(sync.stopped(), vec![b], "only B was stopped");
    // B's work is taken again at once.
    let b_again = long_session(&inst, Some(b));
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!b_again.load(Ordering::SeqCst));

    // A task that serves no particular computer still fails the whole instance.
    inst.call("a test", |_m, ctx| {
        ctx.spawn("a shared task", async {
            panic!("forced fault in a shared task")
        })
    });
    until("the instance failed", || inst.health().is_failed()).await;
    until("every session of it ended", || {
        d_session.load(Ordering::SeqCst)
            && shared.load(Ordering::SeqCst)
            && b_again.load(Ordering::SeqCst)
    })
    .await;
    assert_eq!(inst.faults(), 1);
    set.stop();
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_restart_pause_resets_after_a_healthy_while() {
    let plan = RestartPlan::default();
    assert_eq!(
        (1..=8).map(|n| plan.pause(n)).collect::<Vec<_>>(),
        [1, 2, 4, 8, 16, 32, 60, 60].map(Duration::from_secs)
    );
    assert_eq!(plan.healthy, Duration::from_secs(300));

    let rig = Rig::new("lanes-backoff", &[TransportKind::Local]).await;
    let sync = probe(ModuleId::ProjectSync);
    let set = set_of(&rig, std::slice::from_ref(&sync));
    set.set_restart_plan(RestartPlan {
        first: Duration::from_millis(100),
        max: Duration::from_secs(10),
        healthy: Duration::from_millis(1500),
    });
    let inst = set
        .instance(ModuleId::ProjectSync, TransportKind::Local)
        .unwrap()
        .clone();
    let fault = |n: u32| {
        let inst = inst.clone();
        async move {
            until("it runs", || inst.health().is_running()).await;
            inst.call::<()>("a test", |_m, _ctx| panic!("forced fault"));
            assert!(inst.health().is_failed());
            assert_eq!(inst.faults(), n);
        }
    };
    // Faults in a row: the pause grows (100, 200, 400 ms).
    fault(1).await;
    assert_eq!(inst.fault_streak(), 1);
    fault(2).await;
    assert_eq!(inst.fault_streak(), 2);
    fault(3).await;
    assert_eq!(inst.fault_streak(), 3);
    // Running for a healthy while: the next fault starts the count again.
    until("it runs", || inst.health().is_running()).await;
    tokio::time::sleep(Duration::from_millis(1700)).await;
    fault(4).await;
    assert_eq!(inst.fault_streak(), 1, "back to the shortest pause");
    let t0 = Instant::now();
    until("it runs again", || inst.health().is_running()).await;
    assert!(
        t0.elapsed() < Duration::from_millis(1000),
        "restarted after the shortest pause ({:?})",
        t0.elapsed()
    );
    set.stop();
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_instance_ends_its_sessions_on_its_transport_only() {
    let rig = Rig::new(
        "lanes-stop",
        &[TransportKind::Local, TransportKind::Internet],
    )
    .await;
    let (b, c) = (rig.others[0].id(), rig.others[1].id());
    let screen = rig.recs.get(ModuleId::Screen).clone();
    let camera_mic = rig.recs.get(ModuleId::CameraMic).clone();
    let local_screen = rig
        .set
        .instance(ModuleId::Screen, TransportKind::Local)
        .unwrap()
        .clone();
    let task = long_session(&local_screen, Some(b));

    // Screen sharing on the local transport fails.
    local_screen.call::<()>("a test", |_m, _ctx| panic!("forced fault"));
    assert!(local_screen.health().is_failed());
    until("its own task ended", || task.load(Ordering::SeqCst)).await;
    // Ended on B's lane, right after what it has in hand.
    until("B's watches (local) were ended", || screen.ended(&b) == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(screen.ended(&b), 1, "once");
    assert_eq!(screen.ended(&c), 0, "C's watches (internet) were not");
    assert_eq!(
        camera_mic.ended(&b),
        0,
        "no other module's sessions were ended"
    );

    // Switched off on the internet transport: C's sessions end there.
    rig.set
        .set_enabled(ModuleId::CameraMic, TransportKind::Internet, false);
    until("C's camera sessions ended", || camera_mic.ended(&c) == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(camera_mic.ended(&c), 1);
    assert_eq!(camera_mic.ended(&b), 0);

    // The agent stopping ends nothing one computer at a time: `dispose` closes it all.
    let before = screen.ended.lock().unwrap().len();
    rig.set.stop();
    assert_eq!(screen.ended.lock().unwrap().len(), before);
    assert!(*screen.closed.lock().unwrap());
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stream_that_waited_for_a_stopped_instance_is_refused_with_error() {
    let rig = Rig::new("lanes-refuse", &[TransportKind::Local]).await;
    let gate = Arc::new(Gate::default());
    let mut sync = Probe::new(ModuleId::ProjectSync);
    sync.stuck = Some(gate.clone());
    let sync = Arc::new(sync);
    let set = set_of(&rig, std::slice::from_ref(&sync));
    set.install();
    let (b, hub) = (rig.others[0].clone(), rig.hub.id());

    // The instance is stuck in a link change; an app stream waits behind it.
    set.on_peer(&change(&rig, 0, 1));
    let waiting = tokio::spawn(async move { stopped_with(&b, &hub, StreamKind::App, b"p").await });
    let inst = set
        .instance(ModuleId::ProjectSync, TransportKind::Local)
        .unwrap()
        .clone();
    until("the stream waits on the lane", || inst.queued() == 1).await;
    // Switched off meanwhile, then it answers again.
    inst.set_enabled(false);
    assert_eq!(inst.health(), Health::Disabled);
    gate.open();
    assert_eq!(
        waiting.await.unwrap(),
        Some(u64::from(close_code::ERROR)),
        "refused with the link's error code"
    );
    set.stop();
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_full_lane_keeps_the_newest_link_change() {
    let rig = Rig::new("lanes-full", &[TransportKind::Local]).await;
    let gate = Arc::new(Gate::default());
    let mut jobs = Probe::new(ModuleId::Jobs);
    jobs.stuck = Some(gate.clone());
    let jobs = Arc::new(jobs);
    let set = set_of(&rig, std::slice::from_ref(&jobs));
    let b = rig.others[0].id();
    let inst = set
        .instance(ModuleId::Jobs, TransportKind::Local)
        .unwrap()
        .clone();

    // Stuck hearing change 1; the lane fills up behind it.
    set.on_peer(&change(&rig, 0, 1));
    until("it is stuck in change 1", || inst.busy().is_some()).await;
    for _ in 0..MAX_QUEUED {
        set.on_message(b, &job_report());
    }
    assert_eq!(inst.queued(), MAX_QUEUED);
    // Two link changes while it is full: neither is turned away; the newer replaces
    // the older.
    let mut heard2 = set.on_peer_where(&change(&rig, 0, 2), |m| m == ModuleId::Jobs);
    let heard3 = set.on_peer_where(&change(&rig, 0, 3), |m| m == ModuleId::Jobs);
    assert_eq!(inst.queued(), MAX_QUEUED + 1);
    assert!(!heard2.done());
    // A message past the limit is turned away.
    set.on_message(b, &job_report());
    assert_eq!(inst.queued(), MAX_QUEUED + 1);

    gate.open();
    tokio::time::timeout(Duration::from_secs(10), heard3.wait())
        .await
        .expect("change 3 heard");
    assert!(
        heard2.done(),
        "change 2 is done once the change replacing it was heard"
    );
    assert_eq!(jobs.heard(), vec![1, 3], "the newest change is heard last");
    assert_eq!(jobs.messages.load(Ordering::SeqCst), MAX_QUEUED);
    assert_eq!(inst.queued(), 0);
    set.stop();
    rig.shutdown().await;
}

/// A project-sync module whose streams wait at a gate (a slow lock), then start a long
/// session for the computer they came from.
struct GateThenSession {
    gate: Arc<Gate>,
    entered: AtomicBool,
    session_ended: Arc<AtomicBool>,
    stopped: Mutex<Vec<EndpointId>>,
}

impl FeatureModule for GateThenSession {
    fn id(&self) -> ModuleId {
        ModuleId::ProjectSync
    }

    fn on_stream(
        &self,
        ctx: &Ctx,
        _peer: EndpointId,
        _kind: StreamKind,
        send: SendStream,
        recv: RecvStream,
    ) {
        self.entered.store(true, Ordering::SeqCst);
        self.gate.wait();
        let flag = DropFlag(self.session_ended.clone());
        ctx.spawn("a long session", async move {
            let _flag = flag;
            let _keep = (send, recv);
            tokio::time::sleep(Duration::from_secs(3600)).await;
            Ok(())
        });
    }

    fn stop_peer(&self, _ctx: &Ctx, peer: EndpointId) {
        self.stopped.lock().unwrap().push(peer);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_task_fault_ends_what_the_computers_lane_starts_meanwhile() {
    let rig = Rig::new("lanes-stop-order", &[TransportKind::Local]).await;
    let (b, hub) = (rig.others[0].clone(), rig.hub.id());
    let session_ended = Arc::new(AtomicBool::new(false));
    let m = Arc::new(GateThenSession {
        gate: Arc::new(Gate::default()),
        entered: AtomicBool::new(false),
        session_ended: session_ended.clone(),
        stopped: Mutex::default(),
    });
    let set = ModuleSet::new(Links::new(rig.hub.clone()), vec![m.clone()]);
    set.start();
    set.install();
    let inst = set
        .instance(ModuleId::ProjectSync, TransportKind::Local)
        .unwrap()
        .clone();

    // B's lane is busy setting up a session for one of B's streams.
    let (_send, _recv) = open(&b, &hub, StreamKind::App).await;
    until("the stream is in hand", || m.entered.load(Ordering::SeqCst)).await;
    // Meanwhile a task serving B faults.
    inst.call_for(Some(b.id()), "a test", |_m, ctx| {
        ctx.spawn("a faulty session", async {
            panic!("forced fault in B's session")
        })
    });
    until("the fault was counted", || inst.session_faults() == 1).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        m.stopped.lock().unwrap().is_empty(),
        "B's sessions end on B's lane, after the piece in hand"
    );

    m.gate.open();
    until("the session that stream started ended too", || {
        session_ended.load(Ordering::SeqCst)
    })
    .await;
    until("and the module ended B's sessions", || {
        *m.stopped.lock().unwrap() == vec![b.id()]
    })
    .await;
    assert!(inst.health().is_running(), "{:?}", inst.health());
    assert_eq!(inst.faults(), 0);
    set.stop();
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_instance_ends_a_computer_it_served_that_moved_transport() {
    let rig = Rig::new("lanes-moved", &[TransportKind::Local]).await;
    let (b, hub) = (rig.others[0].id(), rig.hub.id());
    let screen = rig.recs.get(ModuleId::Screen).clone();
    let local_screen = rig
        .set
        .instance(ModuleId::Screen, TransportKind::Local)
        .unwrap()
        .clone();
    // B watches the screen on the home network.
    assert_eq!(
        ask(&rig.others[0], &hub, StreamKind::Screen, b"").await,
        Answer::Ack
    );
    assert!(local_screen.served().contains(&b));
    // B's link moves to the internet; then screen sharing on the home network fails.
    rig.place(0, TransportKind::Internet);
    local_screen.call::<()>("a test", |_m, _ctx| panic!("forced fault"));
    assert!(local_screen.health().is_failed());
    until("B's watches were ended", || screen.ended(&b) == 1).await;
    rig.shutdown().await;
}
