//! Counted events of the keyboard and mouse watch: how many times, never what was
//! typed or moved. The counters only ever go up; the agent reads them for the
//! diagnostics ("the watch was dropped by Windows and put back N times").

use std::sync::atomic::{AtomicU64, Ordering};

static WATCH_DROPPED_AND_RESTORED: AtomicU64 = AtomicU64::new(0);
static WATCH_DROPPED_AND_LOST: AtomicU64 = AtomicU64::new(0);

/// Windows dropped the low-level hooks (its `LowLevelHooksTimeout`: a hook that
/// answered too slowly is removed without a word) and the watchdog put them back.
pub fn count_watch_restored() {
    WATCH_DROPPED_AND_RESTORED.fetch_add(1, Ordering::Relaxed);
}

/// Windows dropped the hooks and they could not be put back.
pub fn count_watch_lost() {
    WATCH_DROPPED_AND_LOST.fetch_add(1, Ordering::Relaxed);
}

/// How often the watch was dropped by Windows and put back, since this program started.
pub fn watch_restored() -> u64 {
    WATCH_DROPPED_AND_RESTORED.load(Ordering::Relaxed)
}

/// How often the watch was dropped and could not be put back.
pub fn watch_lost() -> u64 {
    WATCH_DROPPED_AND_LOST.load(Ordering::Relaxed)
}

/// One plain line for the diagnostics, `None` when nothing was ever dropped.
pub fn line() -> Option<String> {
    let (ok, lost) = (watch_restored(), watch_lost());
    if ok == 0 && lost == 0 {
        return None;
    }
    Some(format!(
        "The keyboard and mouse watch was dropped by Windows {} time(s): put back {ok}, \
         couldn't be put back {lost}.",
        ok + lost
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_go_up_and_the_line_says_how_often() {
        let (a, b) = (watch_restored(), watch_lost());
        count_watch_restored();
        count_watch_restored();
        count_watch_lost();
        assert_eq!(watch_restored(), a + 2);
        assert_eq!(watch_lost(), b + 1);
        let l = line().unwrap();
        assert!(
            l.contains("dropped by Windows") && l.contains("put back"),
            "{l}"
        );
    }
}
