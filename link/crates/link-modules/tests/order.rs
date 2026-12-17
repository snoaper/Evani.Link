//! One computer's work for one module keeps its order when the computer's path moves
//! between the home network and the internet (a LAN path falling back to the relay, or
//! coming back), as it did in Evani.Link 0.6.5: both instances of a module share one
//! backend (one job engine per computer), and the job engine drops any message whose
//! number is not above the last one it handled.
//!
//! From the second review's probe (C1 to C3), which found about one path move in four
//! reordering two back-to-back job messages when each instance had a lane of its own.
//! Each piece of work must also still reach the instance of the transport it came on.

mod support;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::EndpointId;
use link_core::node::PeerStatus;
use link_modules::{Ctx, FeatureModule, Links, ModuleId, ModuleSet, TransportKind};
use link_proto::{JobId, Msg};
use support::*;

const LOCAL: u8 = 0;
const INTERNET: u8 = 1;

fn kind(on: u8) -> TransportKind {
    if on == LOCAL {
        TransportKind::Local
    } else {
        TransportKind::Internet
    }
}

/// A jobs module that records what it hears, in order, from both its instances, and
/// which instance heard it. It can be slow for the first thing one instance hears (a
/// record line on a busy disk, a busy CPU).
struct Order {
    seen: Mutex<Vec<(u32, TransportKind)>>,
    slow_first: Mutex<Option<(TransportKind, Duration)>>,
}

impl Order {
    fn new(slow_first: Option<(TransportKind, Duration)>) -> Arc<Order> {
        Arc::new(Order {
            seen: Mutex::default(),
            slow_first: Mutex::new(slow_first),
        })
    }

    fn seen(&self) -> Vec<(u32, TransportKind)> {
        self.seen.lock().unwrap().clone()
    }

    fn numbers(&self) -> Vec<u32> {
        self.seen().into_iter().map(|(n, _)| n).collect()
    }

    fn len(&self) -> usize {
        self.seen.lock().unwrap().len()
    }

    fn hear(&self, ctx: &Ctx, n: u32) {
        let slow = {
            let mut s = self.slow_first.lock().unwrap();
            match *s {
                Some((t, d)) if t == ctx.transport() => {
                    *s = None;
                    Some(d)
                }
                _ => None,
            }
        };
        if let Some(d) = slow {
            std::thread::sleep(d);
        }
        self.seen.lock().unwrap().push((n, ctx.transport()));
    }
}

struct OrderModule(Arc<Order>);

impl FeatureModule for OrderModule {
    fn id(&self) -> ModuleId {
        ModuleId::Jobs
    }

    fn on_message(&self, ctx: &Ctx, _peer: EndpointId, msg: &Msg) {
        if let Msg::JobHeartbeat { seq, .. } = msg {
            self.0.hear(ctx, *seq);
        }
    }

    fn on_peer(&self, ctx: &Ctx, st: &PeerStatus) {
        self.0.hear(ctx, st.attempt);
    }
}

fn beat(seq: u32) -> Msg {
    Msg::JobHeartbeat {
        job: JobId([7; 16]),
        seq,
    }
}

/// A set with only the order module, whose classifier puts every computer on the
/// transport in the returned switch, as its path would.
fn order_set(rig: &Rig, m: Arc<Order>, start: u8) -> (Arc<ModuleSet>, Arc<AtomicU8>) {
    let on = Arc::new(AtomicU8::new(start));
    let links = Links::new(rig.hub.clone());
    {
        let on = on.clone();
        links.set_classifier(Some(Arc::new(move |_peer, _from_path| {
            Some(kind(on.load(Ordering::SeqCst)))
        })));
    }
    let set = ModuleSet::new(links, vec![Arc::new(OrderModule(m))]);
    set.start();
    (set, on)
}

/// The job engine's rule (link-jobs `JobRecord::accept_seq`): a message whose number is
/// not above the last one handled "must change nothing". The ones it would drop.
fn dropped_by_engine(order: &[u32]) -> Vec<u32> {
    let mut last = 0;
    let mut dropped = Vec::new();
    for &s in order {
        if s <= last {
            dropped.push(s);
        } else {
            last = s;
        }
    }
    dropped
}

async fn heard_all(m: &Order, n: usize) {
    let end = Instant::now() + Duration::from_secs(10);
    while m.len() < n {
        assert!(Instant::now() < end, "timed out: heard {} of {n}", m.len());
        tokio::task::yield_now().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn job_messages_keep_their_order_when_the_path_moves_either_way() {
    let rig = Rig::new("order-messages", &[TransportKind::Local]).await;
    let b = rig.others[0].id();
    for (from, to) in [(LOCAL, INTERNET), (INTERNET, LOCAL)] {
        // The instance of the first transport is busy for 100 ms with message 1.
        let m = Order::new(Some((kind(from), Duration::from_millis(100))));
        let (set, on) = order_set(&rig, m.clone(), from);
        set.on_message(b, &beat(1));
        on.store(to, Ordering::SeqCst); // the path moves
        set.on_message(b, &beat(2));
        set.on_message(b, &beat(3));
        heard_all(&m, 3).await;
        assert_eq!(
            m.seen(),
            vec![(1, kind(from)), (2, kind(to)), (3, kind(to))],
            "in the order they came, each by the instance of the transport it came on"
        );
        set.stop();
    }
    rig.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn link_changes_keep_their_order_when_the_path_moves_either_way() {
    let rig = Rig::new("order-changes", &[TransportKind::Local]).await;
    let b = rig.others[0].id();
    for (from, to) in [(LOCAL, INTERNET), (INTERNET, LOCAL)] {
        let m = Order::new(Some((kind(from), Duration::from_millis(100))));
        let (set, on) = order_set(&rig, m.clone(), from);
        let mut st = rig.hub.peer(&b).expect("B");
        st.attempt = 1;
        set.on_peer(&st);
        on.store(to, Ordering::SeqCst);
        st.attempt = 2;
        set.on_peer(&st);
        heard_all(&m, 2).await;
        assert_eq!(
            m.seen(),
            vec![(1, kind(from)), (2, kind(to))],
            "the module's last view of B is the newest change"
        );
        set.stop();
    }
    rig.shutdown().await;
}

/// The review's probe C3, nothing slowed down: 2000 path moves (half each way), each
/// between two back-to-back job messages as the agent's event loop pushes them, with a
/// link change mixed in every few rounds. Nothing may come out of order, so the job
/// engine drops nothing (the probe saw 476 of 2000 come out of order).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn back_to_back_messages_never_reorder_across_path_moves() {
    let rig = Rig::new("order-stress", &[TransportKind::Local]).await;
    let b = rig.others[0].id();
    let m = Order::new(None);
    let (set, on) = order_set(&rig, m.clone(), LOCAL);
    let mut st = rig.hub.peer(&b).expect("B");
    const ROUNDS: u32 = 2000;
    let mut n = 0;
    let mut want: Vec<(u32, TransportKind)> = Vec::new();
    for round in 0..ROUNDS {
        // Each round moves the path the other way from the last.
        let (from, to) = if round % 2 == 0 {
            (LOCAL, INTERNET)
        } else {
            (INTERNET, LOCAL)
        };
        on.store(from, Ordering::SeqCst);
        n += 1;
        set.on_message(b, &beat(n));
        want.push((n, kind(from)));
        if round % 5 == 0 {
            n += 1;
            st.attempt = n;
            set.on_peer(&st);
            want.push((n, kind(from)));
        }
        on.store(to, Ordering::SeqCst);
        n += 1;
        set.on_message(b, &beat(n));
        want.push((n, kind(to)));
        heard_all(&m, want.len()).await;
    }
    let order = m.numbers();
    let reordered = order.windows(2).filter(|w| w[1] < w[0]).count();
    let dropped = dropped_by_engine(&order);
    println!(
        "{ROUNDS} path moves, each between two job messages: {reordered} came out of order; \
         the engine would drop {}",
        dropped.len()
    );
    assert_eq!(reordered, 0);
    assert!(dropped.is_empty(), "{dropped:?}");
    assert_eq!(
        m.seen(),
        want,
        "each heard once, in order, by the instance of the transport it came on"
    );
    set.stop();
    rig.shutdown().await;
}
