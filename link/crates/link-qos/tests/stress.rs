//! Stress test for the threads that must answer at once (the agent's keyboard and
//! mouse hook thread, its window threads): a thread with a message loop answers a
//! ping every 20 ms while below-normal busy loops fill the one core it may use, the
//! way builds and AI models filled every core during the 16 Nov 2026 freezes.
//!
//! - "before": the thread runs the way the trace caught the WebView2 thread DWM
//!   waited on: priority 5 (below the busy loops' 6) with efficiency mode on.
//! - "after": the same thread after `keep_thread_quick` (window and input roles).
//!
//! Only one core is used (about 6% of a 16-core PC), for about 20 s, and no real
//! input is involved. Slow, so `#[ignore]`: run it with
//! `cargo test -p link-qos --test stress -- --ignored --nocapture`.
#![cfg(windows)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use link_qos::{Pinger, Role, Stats, keep_thread_quick, stats_of};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::{
    BELOW_NORMAL_PRIORITY_CLASS, GetCurrentProcess, GetCurrentThread, GetCurrentThreadId,
    SetPriorityClass, SetThreadAffinityMask, SetThreadInformation, SetThreadPriority,
    THREAD_POWER_THROTTLING_CURRENT_VERSION, THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_BELOW_NORMAL, ThreadPowerThrottling,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_QUIT,
};

const WM_TEST_PING: u32 = 0x8000 + 0x3A2;

#[derive(Clone, Copy, Debug)]
enum Mode {
    Before,
    After(Role),
}

fn pin_to(mask: usize) {
    // SAFETY: the calling thread's pseudo-handle.
    unsafe {
        SetThreadAffinityMask(GetCurrentThread(), mask);
    }
}

fn slow_down_like_the_trace() {
    let s = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
    };
    // SAFETY: the calling thread's pseudo-handle; a valid, sized buffer.
    unsafe {
        let me = GetCurrentThread();
        // Below-normal class (6) minus one: 5, as in the trace.
        let _ = SetThreadPriority(me, THREAD_PRIORITY_BELOW_NORMAL);
        let _ = SetThreadInformation(
            me,
            ThreadPowerThrottling,
            (&s as *const THREAD_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>() as u32,
        );
    }
}

/// One phase: returns the answer delays.
fn phase(mode: Mode, mask: usize, run: Duration) -> Stats {
    let pinger = Arc::new(Pinger::new("The test thread", Duration::from_millis(250)));
    let (tx, rx) = std::sync::mpsc::channel::<u32>();
    let p2 = pinger.clone();
    let victim = std::thread::spawn(move || {
        pin_to(mask);
        match mode {
            Mode::Before => slow_down_like_the_trace(),
            Mode::After(role) => assert!(keep_thread_quick(role)),
        }
        let mut msg = MSG::default();
        // SAFETY: plain message-queue calls on this thread.
        unsafe {
            let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            tx.send(GetCurrentThreadId()).unwrap();
            loop {
                let r = GetMessageW(&mut msg, None, 0, 0);
                if r.0 <= 0 || msg.message == WM_QUIT {
                    break;
                }
                if msg.message == WM_TEST_PING {
                    p2.answered(msg.wParam.0 as u64);
                }
            }
        }
    });
    let tid = rx.recv().unwrap();
    // Busy loops at the process's normal (below-normal class: 6) on the same core.
    let stop = Arc::new(AtomicBool::new(false));
    let burners: Vec<_> = (0..2)
        .map(|_| {
            let stop = stop.clone();
            std::thread::spawn(move || {
                pin_to(mask);
                let mut x = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    x = std::hint::black_box(x.wrapping_mul(6364136223846793005).wrapping_add(1));
                }
            })
        })
        .collect();
    let t0 = Instant::now();
    let mut stuck: Vec<u64> = Vec::new();
    let mut waiting_since: Option<Instant> = None;
    while t0.elapsed() < run {
        match pinger.send() {
            Some(seq) => {
                waiting_since = None;
                // SAFETY: posting numbers only.
                let ok = unsafe {
                    PostThreadMessageW(tid, WM_TEST_PING, WPARAM(seq as usize), LPARAM(0))
                }
                .is_ok();
                if !ok {
                    pinger.cancel(seq);
                }
            }
            None => {
                waiting_since.get_or_insert_with(Instant::now);
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    // A ping still out at the end counts with how long it has waited.
    if let Some(since) = waiting_since {
        stuck.push(since.elapsed().as_micros() as u64 + 20_000);
    }
    stop.store(true, Ordering::Relaxed);
    for b in burners {
        b.join().unwrap();
    }
    // SAFETY: posting a quit to our own thread.
    unsafe {
        let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
    }
    victim.join().unwrap();
    let s = pinger.stats();
    if stuck.is_empty() {
        s
    } else {
        // Merge the unanswered wait in (as the worst case).
        let mut all = vec![(s.max_ms * 1000.0) as u64; 1];
        all.extend(stuck);
        let worst = stats_of(&all);
        Stats {
            max_ms: s.max_ms.max(worst.max_ms),
            ..s
        }
    }
}

#[test]
#[ignore = "slow: about 20 s of one busy core"]
fn message_threads_answer_quickly_on_a_full_core() {
    // The trace's busy work ran below normal (priority 6): so does this test.
    // SAFETY: this test process only.
    unsafe {
        let _ = SetPriorityClass(GetCurrentProcess(), BELOW_NORMAL_PRIORITY_CLASS);
    }
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let core = cores.saturating_sub(1).min(usize::BITS as usize - 1);
    let mask = 1usize << core;
    let before = phase(Mode::Before, mask, Duration::from_secs(10));
    let window = phase(Mode::After(Role::Window), mask, Duration::from_secs(5));
    let input = phase(Mode::After(Role::Input), mask, Duration::from_secs(5));
    println!("STRESS core {core} of {cores}, two below-normal busy loops on it");
    println!("STRESS before (priority 5, efficiency mode on): {before}");
    println!("STRESS after, window thread role:               {window}");
    println!("STRESS after, keyboard and mouse hook role:     {input}");
    assert!(window.max_ms < 100.0, "window role: {window}");
    assert!(input.max_ms < 100.0, "input role: {input}");
    assert!(
        before.max_ms > window.max_ms,
        "the slowed thread should wait longer: {before} vs {window}"
    );
}
