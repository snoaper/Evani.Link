//! Slow, blocking looks (the registry, files, the device list) asked for from code that may run
//! on the agent's async threads (0.6.4): each is kept for a while, done one at a time, and done
//! with [`blocking_look`], so the async threads' other work moves on while it runs.

use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

/// Runs `f`, which blocks, from synchronous code that may be on one of the runtime's async
/// threads: on the agent's multi-thread runtime that thread's other tasks are handed to the
/// others meanwhile (`block_in_place`); anywhere else (a blocking thread, no runtime, a
/// single-thread test runtime) it simply runs.
pub(crate) fn blocking_look<R>(f: impl FnOnce() -> R) -> R {
    use tokio::runtime::{Handle, RuntimeFlavor};
    match Handle::try_current() {
        Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

/// One slow look's last answer, believed for `fresh_for`.
#[derive(Debug)]
pub(crate) struct SlowLook<T> {
    fresh_for: Duration,
    last: Mutex<Option<(Instant, T)>>,
    /// One look at a time; the others take its answer.
    one: Mutex<()>,
}

impl<T: Clone> SlowLook<T> {
    pub(crate) const fn new(fresh_for: Duration) -> SlowLook<T> {
        SlowLook {
            fresh_for,
            last: Mutex::new(None),
            one: Mutex::new(()),
        }
    }

    pub(crate) fn invalidate(&self) {
        let _one = self.one.lock().unwrap_or_else(|e| e.into_inner());
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn fresh(&self) -> Option<T> {
        let g = self.last.lock().unwrap_or_else(|p| p.into_inner());
        g.as_ref()
            .filter(|(at, _)| at.elapsed() < self.fresh_for)
            .map(|(_, v)| v.clone())
    }

    /// The last answer while it is fresh, else `look` again (off the async threads' work).
    pub(crate) fn get(&self, look: impl FnOnce() -> T) -> T {
        if let Some(v) = self.fresh() {
            return v;
        }
        blocking_look(|| {
            let _one = self.one.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(v) = self.fresh() {
                return v;
            }
            let v = look();
            *self.last.lock().unwrap_or_else(|p| p.into_inner()) =
                Some((Instant::now(), v.clone()));
            v
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[test]
    fn a_fresh_answer_is_kept_and_a_stale_one_looked_at_again() {
        let looks = AtomicUsize::new(0);
        let s = SlowLook::new(Duration::from_secs(60));
        let look = || looks.fetch_add(1, Ordering::SeqCst) + 1;
        assert_eq!(s.get(look), 1);
        assert_eq!(s.get(look), 1, "kept while fresh");
        let stale = SlowLook::new(Duration::ZERO);
        assert_eq!(stale.get(look), 2);
        assert_eq!(stale.get(look), 3, "looked at again once stale");
    }

    /// On the agent's runtime a slow look doesn't hold up the other tasks: a ticker on the same
    /// two threads keeps ticking while four slow looks block.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn slow_looks_leave_the_async_threads_free() {
        let s = Arc::new(SlowLook::new(Duration::ZERO));
        let ticks = Arc::new(AtomicUsize::new(0));
        let t = ticks.clone();
        let ticker = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(10)).await;
                t.fetch_add(1, Ordering::SeqCst);
            }
        });
        let looks: Vec<_> = (0..4)
            .map(|_| {
                let s = s.clone();
                tokio::spawn(async move {
                    s.get(|| std::thread::sleep(Duration::from_millis(300)));
                })
            })
            .collect();
        for l in looks {
            l.await.unwrap();
        }
        ticker.abort();
        // Four looks one at a time take about 1.2 s; the ticker ran through them.
        assert!(
            ticks.load(Ordering::SeqCst) > 30,
            "{} ticks",
            ticks.load(Ordering::SeqCst)
        );
    }

    #[test]
    fn without_a_runtime_it_simply_runs() {
        assert_eq!(blocking_look(|| 7), 7);
    }

    #[tokio::test]
    async fn on_a_single_thread_test_runtime_it_simply_runs() {
        assert_eq!(blocking_look(|| 8), 8);
    }
}
